# Test review, 2026-12-01

This page records a review of every test in the workspace. The goal: remove duplicate tests and merge tests that share an expensive set-up, with no loss of coverage. No production code changed.

## Result

- 10 GUI tests and 1 broker test are gone. Their assertions now live in other tests (see the tables). One GUI test was split in two, so the GUI count is 9 fewer (253 to 244).
- The GUI broker suite is about 15 s faster (44 s to 27 s): the longest test went from 40 s to 23 s.
- The core broker suites did not get faster. Section "Why the core suites did not move" tells why.
- All suites passed three times in a row on the final tree.

## Method

- Each test was read and listed by what it checks, not by name.
- A test was removed only if another test makes the same assertion on the same code path.
- A test was merged only if the tests share a window or a connection, and each step starts from a state that the earlier step leaves valid.
- No assertion was made weaker. No production code was touched (`compose.rs` has test accessors; they stay as they are).

## Measurements

The machine has 6 cores. The tests run in parallel, so "wall" is the time of the binary and "sum" is the total of the test times. A second agent ran its own cargo tests on the same machine during some runs. Treat differences under about 1 s as noise.

### Before and after

| Suite (command) | Tests before | Tests after | Wall before | Wall after (3 runs) |
| --- | --- | --- | --- | --- |
| `cargo test --workspace`, navigator-app | 245 | 238 | 42.6 s | 24.6 s, 24.9 s, 24.9 s |
| `cargo test --workspace`, navigator-core lib | 183 (1 ignored) | 183 (1 ignored) | 5.0 s | 4.9 s, 4.9 s, 4.9 s |
| `net_fake` | 47 (3 ignored) | 47 (3 ignored) | 25.1 s | 25.1 s, 25.2 s, 25.1 s |
| `net_fd_leak` | 1 | 1 | 1.0 s | 1.0 s |
| navigator-update (lib and 5 test files) | 50 | 50 | 0.2 s | 0.1 s |
| GUI broker suite (`-p navigator-app --features broker-tests`) | 253 | 244 | 44.2 s | 27.6 s, 27.1 s, 27.1 s |
| `net_mosquitto` | 28 | 28 | 12.7 s | 12.4 s, 12.6 s, 12.6 s |
| `broker_matrix` | 22 | 21 | 5.6 s | 5.4 s, 5.5 s, 5.4 s |
| `net_keepalive_tasks` | 1 | 1 | 4.2 s | 4.2 s |
| `net_system_ca` | 1 (1 ignored) | 1 (1 ignored) | 0.1 s | 0.1 s |
| `broker_compat`, Mosquitto only | 8 | 8 | not run | 6.6 s, 3.6 s, 3.5 s |

Notes:

- The `navigator-app` rows in the workspace run need no broker. The broker row adds the tests that need Mosquitto.
- The sum of the GUI test times is about 109 s before and 101 s to 103 s after. The sum moves little, because the long tests were split, not removed. The wall time is set by the longest test.
- `broker_compat` is unchanged. It was not part of the first baseline run. The table has the three runs on the new tree. EMQX and HiveMQ were down, so their legs were skipped (`--skip emqx:: --skip hivemq::`). The code of those legs was still reviewed.
- `load_ci` (a release-mode load test) and `soak` were not run. No test in them changed.

### Slowest 20 tests before

| Time | Test |
| --- | --- |
| 40.1 s | `rows_out_of_view_are_not_built_and_tab_still_walks_them` |
| 12.7 s | `a_removal_reaches_the_resumed_session` |
| 12.5 s | `a_cron_job_every_second_publishes_about_once_a_second` |
| 11.0 s | `v5_write_timeout_alone_is_a_temporary_failure` |
| 10.8 s | `black_hole::a_black_hole_dial_ends_with_the_real_connect_deadline` |
| 10.0 s | `v5_tcp_half_payload_with_the_real_frame_check` |
| 10.0 s | `v5_tcp_stalled_write_with_the_real_operation_timeout` |
| 8.9 s | `focus_in_a_hidden_user_property_row_scrolls_to_it` |
| 8.0 s | `v5_tls_stalled_handshake_with_the_real_timer` |
| 7.1 s | `many_filters_and_a_slow_ui_lose_no_result` |
| 5.4 s | `a_reconnect_resubscribes_the_latest_filters_options_and_reqs` |
| 5.1 s | `v5_wss_stalled_upgrade_is_a_temporary_timeout_with_the_real_timer` |
| 5.1 s | `v5_server_keep_alive_5_s_is_followed` |
| 5.1 s | `half_binary_frame::v3_wss` |
| 5.1 s | `half_binary_frame::v5_ws` |
| 4.4 s | `a_scheduled_job_publishes_at_its_interval_waits_through_a_reconnect_and_stops_after_n` |
| 4.4 s | `scheduled_qos_1_publishes_keep_to_half_of_a_small_broker_window` |
| 4.3 s | `missing_pingresp::v3_wss` |
| 4.3 s | `missing_pingresp::v3_tls` |
| 4.2 s | `v5_missing_pingresp_with_publishes` |

### Slowest 20 tests after (run 1)

| Time | Test |
| --- | --- |
| 23.2 s | `tab_walks_down_through_rows_that_are_not_built_and_shift_tab_skips_none` |
| 22.6 s | `shift_tab_walks_up_through_rows_that_are_not_built_and_the_area_follows` |
| 12.6 s | `a_cron_job_every_second_publishes_about_once_a_second` |
| 12.4 s | `a_removal_reaches_the_resumed_session` |
| 11.0 s | `v5_write_timeout_alone_is_a_temporary_failure` |
| 10.8 s | `black_hole::a_black_hole_dial_ends_with_the_real_connect_deadline` |
| 10.0 s | `v5_tcp_half_payload_with_the_real_frame_check` |
| 10.0 s | `v5_tcp_stalled_write_with_the_real_operation_timeout` |
| 8.0 s | `v5_tls_stalled_handshake_with_the_real_timer` |
| 6.7 s | `many_filters_and_a_slow_ui_lose_no_result` |
| 6.6 s | `mosquitto::v3_retained_delivery_and_clear` |
| 5.1 s | `v5_wss_stalled_upgrade_is_a_temporary_timeout_with_the_real_timer` |
| 5.1 s | `a_reconnect_resubscribes_the_latest_filters_options_and_reqs` |
| 5.1 s | `v5_server_keep_alive_5_s_is_followed` |
| 5.1 s | `half_binary_frame::v3_wss` |
| 5.1 s | `half_binary_frame::v5_ws` |
| 5.1 s | `mosquitto::tcp_and_websocket_round_trip_with_properties` |
| 5.1 s | `mosquitto::v3_persistent_session_keeps_queued_message` |
| 5.0 s | `mosquitto::v3_tcp_and_websocket_round_trip` |
| 5.0 s | `mosquitto::restart_reconnects_and_resubscribes` |

## Removed and merged tests

### GUI (`crates/navigator-app/src/ui/gui_round_trip.rs`)

| Removed test | Covering test | What moved |
| --- | --- | --- |
| `focus_in_a_hidden_user_property_row_scrolls_to_it` | `shift_tab_walks_up_through_rows_that_are_not_built_and_the_area_follows` | The area shows the last row first (`offset < 0`). Shift+Tab walks up to the first row. The offset at the first row is within 0 and -30 px. The new test does this with 25 rows, not 12. |
| `rows_out_of_view_are_not_built_and_tab_still_walks_them` | Split into the two tests of this row | The Shift+Tab walk and its draw-count checks are in `shift_tab_walks_up_...`. The Tab walk, the "last row in view" check and the "Shift+Tab skips no row" check are in `tab_walks_down_...`. |
| `a_taller_window_builds_the_rows_that_it_shows_in_its_first_frame` | `shift_tab_walks_up_through_rows_that_are_not_built_and_the_area_follows` | Same steps at the end: 600 px window, focus in the last row, scroll to the top, resize to 1100 px, then `resized_rows >= drawn_rows`. The window starts at 900 px, not 1400 x 600. |
| `a_long_result_line_keeps_the_focused_property_row_in_view` (the stacks test had the name `the_composer_stacks_its_property_rows_from_its_own_width`) | `the_composer_stacks_its_property_rows_from_its_own_width_and_keeps_the_focused_row_in_view` | Same steps at the end: 960 x 600 window, the focused row is in view, a long result line is set, the row stays in view. |
| `a_wrong_field_below_the_fold_scrolls_into_view` | `enter_in_a_field_shows_the_wrong_field_and_focuses_it` | Both tests did the same set-up (new sheet, invalid Will delay, Enter). The bounds check is now after the probe checks. |
| `discard_changes_in_the_sheet_focuses_the_menu_button` | `escape_and_discard_in_the_sheet_from_the_connection_menu_focus_the_menu_button` (it also holds `escape_in_the_sheet_from_the_connection_menu_focuses_the_menu_button`) | Each of the two menu rows runs both flows: Escape, then a changed sheet with Escape and Discard. |
| `escape_in_a_composer_menu_returns_the_focus_to_its_button` | `escape_in_a_menu_returns_the_focus_to_its_button` | The composer menus run after the title bar menus, in the same window. |
| `show_more_stays_available_while_a_new_message_of_the_topic_formats` | `show_more_comes_with_a_finished_render_and_applies_to_the_newest_message_of_a_busy_topic` (the old name of the host test: `show_more_applies_to_the_newest_message_of_a_busy_topic`) | A 300 KiB message after the first text: the job runs, and Show more stays available. 300 KiB is over the 256 KiB first-part limit, as in the old test. |
| `a_finished_render_draws_the_pane` | `show_more_comes_with_a_finished_render_and_applies_to_the_newest_message_of_a_busy_topic` | No Show more before the render ends. It appears after a draw with no other event. |
| `a_broker_message_for_the_shown_topic_updates_the_pane` and `a_palette_action_chosen_after_the_state_changed_does_not_run` | `a_message_goes_through_the_broker_and_comes_back_as_received_and_in_the_pane` (the old name of the host test: `a_message_goes_through_the_broker_and_comes_back_as_received`) | One window. The pane part runs after the first subscribe. The palette part runs after the Connect button disconnects and a second Connect (the connection is made twice). |

The two walk tests are a split, not a merge. One test took 40 s on one thread. Two tests take about 23 s each, and `focus_in_a_hidden_...` and `a_taller_...` now ride on the first one. The sum of the three old tests was 51 s. The sum of the two new tests is 46 s. The Tab walk starts at the first row with the area at the top, as before. The test focuses the row handle, so it needs no Shift+Tab walk first.

### Broker (`crates/navigator-core/tests/broker_matrix.rs`)

| Removed test | Covering test | What moved |
| --- | --- | --- |
| `one_mib_over_tcp` | `v5_forwarded_copy_carries_a_topic_alias` | Both tests run MQTT 5 on plain TCP at the anonymous listener. Both send a QoS 1 packet of 1 MiB minus 3 bytes and of exactly 1 MiB, and check the received payload size and the PUBACK result with its `op_id` (the proxy test now checks the `op_id` too). The second test goes through a pass-through proxy and also checks the packets on the wire. The doc comment of `one_mib_round_trip` says so. |

`docs/plans/phase-8-verification.md` still names `one_mib_over_tcp`. That page is history. It stays as it is.

## Considered and kept

### GUI

| Test | Why it stays |
| --- | --- |
| `shift_tab_to_a_hidden_remove_button_scrolls_to_its_row` | Its end state (extra standard properties, narrow window) would break the layout checks of the other composer tests. |
| `the_composer_stacks_...` and `a_full_composer_keeps_the_publish_button_above_the_status_bar` | The full composer test changes the global theme font size (zoom). The state would leak into the stack test. |
| `the_pane_draws_for_its_topic_and_not_for_other_topics`, `the_composer_draws_for_its_inputs_and_not_for_a_flood` | They count renders. An earlier step in the same window would change the counts. |
| `a_cron_job_every_second_publishes_about_once_a_second` | Cron times follow the wall clock. 10 messages need about 10.8 s of real time. The test proves that the refill works after the first answer. |
| `scheduled_qos_1_publishes_keep_to_half_of_a_small_broker_window` | It needs the second Mosquitto (port 18860, Receive Maximum 2). The other scheduled test uses port 18830. |
| `the_schedule_dialog_...` and `the_cron_builder_...` | Different dialog tabs. The two tests start a job the same way, but each checks other fields and other end states. |
| `wildcard_subscriptions_...` and `clear_drops_what_came_before_it_and_keeps_the_rest` | Different state (pause, epoch, filters, tree). Merging would couple the steps. |
| `a_certificate_without_a_key_opens_its_section_and_takes_the_focus`, `a_certificate_without_a_key_does_not_block_a_tcp_save`, `enter_in_a_valid_form_saves_and_connects` | They look alike (new sheet, Enter), but each starts from another draft and checks another end state (blocked save, TCP save, saved and connecting). A merge was tried. It gave a form check that is not a plain valid form, so each test stays. Each takes about 0.7 s. |
| Title bar, `tab_reaches_the_message_list`, `app_shortcuts_...` | Each one takes 0.1 s to 0.2 s. A window opens in about 0.05 s, so there is nothing to save. |
| The pure unit tests of `ui.rs`, `schedule.rs`, `cron.rs`, `composer.rs`, `store.rs` and the other modules | No true duplicate. For example, `convert_to_base64_from_text_and_hex` and `text_and_hex_convert_exactly` check different conversions. |

### Core broker tests: twins that stay

Each twin stays because the code differs. The file comment names that code.

| Twins | Code that differs |
| --- | --- |
| `net_fake`: the diagonal cases of `stalled_write`, `missing_pingresp`, `half_fixed_header`, `half_binary_frame`, `trickle`, `ack_wait_cancelled_by_close`, `disconnect_while_a_half_frame_waits`, `big_header`, `websocket_frames`, `missing_cert_with_reset` | Each case runs the transports and the two versions on a diagonal. TLS, WS and WSS use other layers (TLS record buffer, WebSocket sink, `wire.rs`). v3 and v5 differ in the codec. The close of WS and WSS waits up to 1 s more. |
| `net_fake`: `v5_missing_pingresp_with_publishes` next to `missing_pingresp::v5_tcp` | The second has no publishes. Publishes must not hide a dead peer. The idle plain-TCP case has no other test in the default run (only the ignored `v5_keep_alive_60_s` and `v3_keep_alive_70_s` use it). |
| `net_fake`: `v5_mtls_over_wss` and `broker_matrix::mtls_over_secure_websocket` | The broker tests run only on Linux in CI. The fake case is the Windows and macOS smoke test for client certificates over WSS (its comment says so). |
| `net_fake`: the real-value timer tests | The rule: one test for each timer at its shipped value. |
| `broker_matrix`: `wrong_password_fails_without_retry` and `v3_wrong_password_fails_without_retry` | MQTT 3.1.1 has a return code (5). MQTT 5 has a reason code. The decode paths differ, and so do the texts that the test checks. |
| `broker_matrix`: `password_tcp`, `v3_anonymous_tcp`, `v3_password_tcp`, `tls_with_test_ca`, `mtls_with_client_certificate`, `secure_websocket_with_test_ca`, `v3_secure_websocket_with_test_ca`, `tls_with_a_dns_name`, `secure_websocket_with_a_dns_name` | Each uses a listener, a credential type or a version that no other test uses in this combination. `v3_password_tcp` sends the user name and password in the MQTT 3.1.1 CONNECT, which has its own encoder and CONNACK codes. The two DNS-name tests dial `localhost`, not an IP address, with certificate checks on (the comment of `dns_name_round_trip` names SNI, host name verification and the WebSocket authority). They take 5 ms to 60 ms. |
| `broker_matrix`: `one_mib_over_websocket`, `one_mib_over_secure_websocket`, `v3_one_mib_over_secure_websocket` | WS frames and WSS frames carry the large packet through other code than TCP. MQTT 3.1.1 has its own size rule. |
| `net_mosquitto`: `a_removal_while_offline_reaches_a_resumed_session` and its v3 twin `v3_a_removal_while_offline_reaches_a_resumed_session` | The v5 test removes the filter while the net thread is in the back-off (`Reconnecting`). The answer is `Ok` and the removal is sent after the CONNACK. Step 2 of `a_removal_reaches_the_resumed_session` cuts the line and sends the UNSUBSCRIBE at once, so its first event can be `Ok` or the error of the lost request. It does not prove the offline `Ok`. MQTT 3.1.1 has no session expiry (Clean Session off, D3). |
| `net_mosquitto`: `a_clean_session_forgets_the_filters` and `v3_clean_session_keeps_nothing` | The v3 test covers the Clean Session flag. The v5 test covers the Clean Start flag and the new subscribe. |
| `broker_compat`: all 8 tests for each broker, including the v3 twins and the restart test | They are the cross-broker proof. Each broker has its own behaviour. Only the Mosquitto leg could run here. |

### Core broker tests: other candidates

| Candidate | Decision |
| --- | --- |
| The four `expect_silence` waits (2 s each) in `a_removal_reaches_the_resumed_session`, the other `expect_silence` calls and the 500 ms sleeps before them | They are the only way to prove that nothing arrives. A canary message needs a second subscription. That changes the session filter sets that these tests assert (`filters == [topic]`, `f.is_empty()`) and leaves events in the queue that the next step reads. The saving would be about 5 s on one binary. Not done. |
| `subscribe_publish_receive_and_disconnect`: the 300 ms silence at the end | It checks very little. `disconnect_stops_incoming` does the real check (a second client publishes after the disconnect). The step costs 0.3 s. Not changed. |
| `connection_details_come_once_for_each_connect` and `sequence_numbers_order_messages_and_reconnects` | Both cut the line with the proxy. The first reads raw events in strict order (no subscribe). The second needs a subscribe and skips events. They cannot share a flow. |
| `slow_ui_still_gets_every_publish_result` and `many_filters_and_a_slow_ui_lose_no_result` | The first sends 1000 QoS 0 messages with no filter. The second sends QoS 1 messages with 3000 filters. The paths differ (Sent and Acknowledged results, auto subscribe). |
| Join the `net_fake` twins with `tokio::join!` (as `anonymous_transports_and_tls_failures` does) | This is the only lever left for `net_fake`. The tight-timer cases have less than 1 s of slack. The stalled-write cases push about 20 MB each. Running them together invites flakes. Not done. |
| `round_costs` in `store.rs` | It prints times and has no timing assert (it only requires that every insert is stored), and it repeats the fill of `perf_sanity_with_100k_topics_and_10k_rows`. Setting it to ignored saves 1.9 s of CPU, but not wall time (the lib wall is set by `a_full_log_keeps_...`, 4.9 s). `perf-backlog-verification.md` names it. Not changed. |
| Two fake brokers: `tests/common/fake.rs` and the `Fake` in `net.rs` tests | The unit tests in `net.rs` need crate internals. Sharing one fake is a larger change. It is not a duplicate test. Noted for later. |

## Why the core suites did not move

- `broker_matrix` takes 5.4 s. Its longest test is `v5_server_keep_alive_5_s_is_followed`, a real wait of 5 s.
- `net_mosquitto` takes 12.7 s. Its longest test is `a_removal_reaches_the_resumed_session`: four steps, each with a 0.5 s sleep and a 2 s silence check (about 10 of its 12.7 s). The steps share one broker session, so they cannot run at the same time.
- `net_fake` takes 25 s. The test threads are the limit: 127 s of mostly sleeping tests on 6 threads. The real-timer tests (5 s to 11 s each) are required by the rule of one test for each timer.
- The tests in these files were already lean. The twins were already limited to the places where the code differs.

## Bugs found

None. Two notes about test helpers:

- `publish(..., first = true)` opens the composer with Ctrl+Shift+N and expects an empty draft. The merged broker test sends its first message with the composer closed (`first = true`) and the next messages with the composer open (`first = false`). This is a property of the helper, not a product bug.
- `round_costs` and the 300 ms tail of `subscribe_publish_receive_and_disconnect` check little (see above).

## Gates

- `cargo fmt --all --check`: passed.
- `cargo clippy --workspace --all-targets -- -D warnings`: passed. The same with `--all-features`: passed.
- `cargo test --workspace`: passed three times.
- `cargo test -p navigator-app --features broker-tests`: passed three times (244 tests).
- `net_mosquitto`, `broker_matrix`, `net_keepalive_tasks`, `net_system_ca`, `net_fake`, `net_fd_leak` and the Mosquitto leg of `broker_compat`, with `--features broker-tests`: passed three times.
- Not run: the EMQX and HiveMQ legs of `broker_compat` (the brokers were down), `load_ci`, `soak`.
