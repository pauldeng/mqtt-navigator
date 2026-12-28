//! End to end: the tests use only the window. They connect, subscribe, publish and read the
//! messages back from the list, through a real broker (`tests/broker/up.sh mosquitto`).

use std::time::{Duration, Instant};

#[cfg(feature = "broker-tests")]
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::InputState;
use gpui_kit::{
    AppContext, AsKeystroke as _, Entity, Modifiers, TestAppContext, VisualTestContext, px, size,
};
use navigator_core::net::{Profile, Transport};
use navigator_core::settings::{Load, Settings};
use navigator_core::store::{Direction, RowView};
use uuid::Uuid;

use super::View;
use super::{ConnState, Navigator, SubState};

/// A short random id. The GUI types each character, so a full UUID costs time.
fn rid() -> String {
    Uuid::new_v4().simple().to_string()[..8].to_owned()
}

/// Every row of the message list: direction, topic and payload text.
fn rows(v: &Navigator) -> Vec<(Direction, String, String)> {
    (0..v.store.list_len())
        .filter_map(|i| match v.store.list_row(i)? {
            RowView::Message {
                topic,
                msg,
                direction,
                ..
            } => Some((
                direction,
                topic.to_string(),
                String::from_utf8_lossy(&msg.payload).into_owned(),
            )),
            _ => None,
        })
        .collect()
}

/// Runs the test executor and the real net thread until `done`. The test clock is not real time,
/// so each turn moves it on and then sleeps a little.
fn wait(
    cx: &mut VisualTestContext,
    what: &str,
    mut done: impl FnMut(&mut VisualTestContext) -> bool,
) {
    cx.executor().allow_parking();
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(
            Instant::now() < end,
            "no {what} after 10 s. Is the broker on localhost:18830 (tests/broker/up.sh mosquitto)?"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Lets `d` of real time pass: the test clock moves on, and the executor and the net thread run.
fn pass_time(cx: &mut VisualTestContext, d: Duration) {
    cx.executor().allow_parking();
    let end = Instant::now() + d;
    while Instant::now() < end {
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A real mouse click in the middle of the element that has this debug selector.
fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("no element with the debug selector {selector:?}"));
    cx.simulate_click(bounds.center(), Modifiers::none());
}

/// A real double click: the second press has a click count of 2.
fn double_click(cx: &mut VisualTestContext, selector: &'static str) {
    use gpui_kit::{MouseButton, MouseDownEvent, MouseUpEvent};
    let at = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("no element with the debug selector {selector:?}"))
        .center();
    for n in 1..=2 {
        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: at,
            click_count: n,
            ..Default::default()
        });
        cx.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: at,
            click_count: n,
            ..Default::default()
        });
    }
}

/// Opens the composer with Ctrl+Shift+N, fills it and clicks Send. The shortcut focuses the
/// topic while it is empty, and the payload after that: then Shift+Tab goes back to the topic.
fn publish(cx: &mut VisualTestContext, topic: &str, text: &str, first: bool) {
    cx.simulate_keystrokes("secondary-shift-n");
    if !first {
        cx.simulate_keystrokes("shift-tab");
    }
    cx.simulate_keystrokes("secondary-a");
    cx.simulate_input(topic);
    // Tab moves the focus from the topic to the payload.
    cx.simulate_keystrokes("tab secondary-a");
    cx.simulate_input(text);
    click(cx, "send");
}

/// Types a filter in the input of the left pane, presses Enter and waits for the SUBACK.
fn subscribe(cx: &mut VisualTestContext, nav: &Entity<Navigator>, f: &str) {
    let input: Entity<InputState> = nav.read_with(cx, |v, _| v.sub_input.clone());
    cx.update(|w, cx| input.update(cx, |i, cx| i.focus(w, cx)));
    cx.simulate_input(f);
    cx.simulate_keystrokes("enter");
    wait(cx, &format!("SUBACK for {f}"), |cx| {
        nav.read_with(cx, |v, _| {
            v.subs
                .rows
                .iter()
                .any(|s| &*s.filter == f && matches!(s.state, SubState::Active(_)))
        })
    });
}

/// Opens the window with a saved profile for the test Mosquitto, and clicks Connect.
fn start(cx: &mut TestAppContext) -> (VisualTestContext, Entity<Navigator>) {
    start_on(cx, 18830, false)
}

/// `start` for another port of the test brokers (18860: Receive Maximum 2) and with MQTT 5 if
/// `v5` (the CONNACK facts of the broker, such as its Receive Maximum, come with MQTT 5 only).
fn start_on(
    cx: &mut TestAppContext,
    port: u16,
    v5: bool,
) -> (VisualTestContext, Entity<Navigator>) {
    let (mut cx, nav) = open_on(cx, port, v5);
    click(&mut cx, "connect");
    wait(&mut cx, "connection", |cx| {
        nav.read_with(cx, |v, _| v.status.state == ConnState::Connected)
    });
    (cx, nav)
}

/// Opens the window with a saved profile for the test Mosquitto. It does not connect.
fn open(cx: &mut TestAppContext) -> (VisualTestContext, Entity<Navigator>) {
    open_on(cx, 18830, false)
}

fn open_on(cx: &mut TestAppContext, port: u16, v5: bool) -> (VisualTestContext, Entity<Navigator>) {
    // An in-memory keyring: the test never reads the keyring of the user.
    // The net thread wakes tasks of the UI at any time. The test must not stop it.
    cx.executor().allow_parking();
    keyring_core::set_default_store(keyring_core::mock::Store::new().expect("mock keyring"));
    cx.update(|cx| {
        gpui_kit::init(cx);
        super::init(cx);
    });
    let profile = Profile {
        name: "gui round trip".into(),
        host: "localhost".into(),
        port,
        protocol: if v5 {
            navigator_core::net::Protocol::V5
        } else {
            Profile::default().protocol
        },
        transport: Transport::Tcp,
        client_id: format!("nav-gui-{}", Uuid::new_v4()),
        // The default profile subscribes to `#`. The tests subscribe by themselves.
        subscriptions: Vec::new(),
        ..Profile::default()
    };
    let mut settings = Settings {
        last_profile_id: Some(profile.id),
        profiles: vec![profile],
        ..Settings::default()
    };
    // No update check: it is a real network request.
    settings.ui.check_updates = false;
    let load = Load {
        settings,
        notice: None,
        read_only: false,
    };
    open_load(cx, load)
}

/// Opens the window with these settings. It does not connect.
fn open_load(cx: &mut TestAppContext, load: Load) -> (VisualTestContext, Entity<Navigator>) {
    open_cli(cx, load, None)
}

/// Opens the window with these settings and a command line profile (it connects at once).
fn open_cli(
    cx: &mut TestAppContext,
    load: Load,
    cli: Option<navigator_core::net::ConnectConfig>,
) -> (VisualTestContext, Entity<Navigator>) {
    let opened = cx.update(|cx| {
        gpui_kit::open_window(
            gpui_kit::WindowOptions {
                window_bounds: Some(gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds {
                    origin: Default::default(),
                    size: size(px(1400.), px(900.)),
                })),
                ..Default::default()
            },
            cx,
            move |window, cx| {
                cx.new(|cx| {
                    Navigator::new(
                        cli,
                        load,
                        jiff::tz::TimeZone::UTC,
                        Vec::new(),
                        None,
                        window,
                        cx,
                    )
                })
            },
        )
    });
    let (win, nav) = cx
        .foreground_executor()
        .block_test(opened)
        .expect("open the window");
    let cx = VisualTestContext::from_window(win, cx);
    cx.run_until_parked();
    (cx, nav)
}

/// One window: a message goes through the broker and comes back as Received, a
/// message of the shown topic reaches the pane, the Connect button disconnects, and a palette
/// action that the user chooses after the connection dropped does not run.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn a_message_goes_through_the_broker_and_comes_back_as_received_and_in_the_pane(
    cx: &mut TestAppContext,
) {
    let (mut cx, nav) = start(cx);
    let cx = &mut cx;

    // Control: a message to hello/world before any subscription. It must never come back.
    let control = format!("c-{}", rid());
    publish(cx, "hello/world", &control, true);

    subscribe(cx, &nav, "hello/world");

    // A message that the broker sends for the shown topic reaches the pane through the merge, and
    // the pane shows the new text.
    let topic = format!("pane/{}", rid());
    subscribe(cx, &nav, &topic);
    publish(cx, &topic, "one", false);
    wait(cx, "the first message", |cx| {
        nav.read_with(cx, |v, _| v.store.find(&topic).is_some())
    });
    nav.update(cx, |v, cx| {
        let id = v.store.find(&topic).expect("node");
        v.select(id, v.gate.generation(), v.store.epoch(), false, cx);
    });
    wait(cx, "the first text in the pane", |cx| {
        nav.read_with(cx, |v, cx| v.pane.read(cx).insp.full == "one")
    });
    publish(cx, &topic, "two", false);
    wait(cx, "the second text in the pane", |cx| {
        nav.read_with(cx, |v, cx| v.pane.read(cx).insp.full == "two")
    });

    // "Delete retained message…" in the `⋯` menu of the pane: the menu closes first, and Cancel gives the
    // focus back to the button, not to the root.
    insert_msg_retained(cx, &nav, &topic);
    draw_twice(cx);
    click(cx, "details-more");
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_keystrokes("end enter");
    cx.run_until_parked();
    draw_twice(cx);
    assert!(
        cx.update(|w, cx| w.has_active_dialog(cx)),
        "the menu did not open the question"
    );
    cx.simulate_keystrokes("escape");
    settle_dialog(cx);
    let more = nav.read_with(cx, |v, cx| v.pane.read(cx).insp.more_focus.clone());
    assert!(
        cx.update(|w, _| more.is_focused(w)),
        "the button of the pane has no focus after Cancel"
    );
    // Tab to "Delete from broker" and Enter presses that button (the dialog does not take
    // the Enter as its own confirm and close).
    click(cx, "details-more");
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_keystrokes("end enter");
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_keystrokes("tab");
    press(cx, "enter");
    settle_dialog(cx);
    wait(cx, "the clear of the retained message", |cx| {
        nav.read_with(cx, |v, _| {
            rows(v).contains(&(Direction::Sent, topic.clone(), String::new()))
        })
    });

    // JSON mode: the text is not JSON, so the composer warns, and Publish still sends it.
    let mode = cx
        .debug_bounds("payload-mode")
        .expect("payload mode switch");
    let json_tab = gpui_kit::point(mode.origin.x + mode.size.width * 5. / 6., mode.center().y);
    cx.simulate_click(json_tab, gpui_kit::Modifiers::none());
    let text = format!("h-{}", rid());
    publish(cx, "hello/world", &text, false);

    // The broker sends it back: a Received row. Our own Sent row is there too.
    wait(cx, &format!("Received row {text:?}"), |cx| {
        nav.read_with(cx, |v, _| {
            rows(v).contains(&(Direction::Received, "hello/world".into(), text.clone()))
        })
    });
    assert!(nav.read_with(cx, |v, c| v.comp.read(c).mode
        == crate::composer::PayloadMode::Json));
    assert!(
        cx.debug_bounds("json-warning").is_some(),
        "the warning is not drawn"
    );
    let all = nav.read_with(cx, |v, _| rows(v));
    assert!(
        all.contains(&(Direction::Sent, "hello/world".into(), text.clone())),
        "no Sent row in {all:?}"
    );
    assert!(
        all.contains(&(Direction::Sent, "hello/world".into(), control.clone())),
        "no Sent control row in {all:?}"
    );
    assert!(
        !all.iter()
            .any(|(d, _, p)| *d == Direction::Received && *p == control),
        "the control came back without a subscription: {all:?}"
    );

    // The ✕ of the composer closes it.
    click(cx, "composer-close");
    cx.run_until_parked();
    assert!(
        !nav.read_with(cx, |v, c| v.comp.read(c).vis.open),
        "the composer is still open"
    );

    // The same button disconnects.
    click(cx, "connect");
    wait(cx, "disconnect", |cx| {
        nav.read_with(cx, |v, _| v.status.state == ConnState::Disconnected)
    });

    // The palette list is a snapshot. A "Disconnect" chosen after the connection dropped must not
    // start a connection: the action is checked again when it runs.
    click(cx, "connect");
    wait(cx, "the second connection", |cx| {
        nav.read_with(cx, |v, _| v.status.state == ConnState::Connected)
    });
    cx.simulate_keystrokes("secondary-k");
    cx.simulate_input("Disconnect");
    // The connection drops while the palette is open.
    nav.update(cx, |v, _| v.net.disconnect());
    wait(cx, "disconnect", |cx| {
        nav.read_with(cx, |v, _| v.status.state == ConnState::Disconnected)
    });
    let before = cx.update(|w, cx| w.notifications(cx).len());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(nav.read_with(cx, |v, _| {
        v.status.state == ConnState::Disconnected && !v.connecting()
    }));
    // The palette says why nothing happened.
    assert_eq!(cx.update(|w, cx| w.notifications(cx).len()), before + 1);
}

/// The click on the element `selector` at `x` of its width (0 is the left edge, 1 the right edge):
/// one segment of a tab bar.
fn click_at(cx: &mut VisualTestContext, selector: &'static str, x: f32) {
    let b = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("no element with the debug selector {selector:?}"));
    let at = gpui_kit::point(b.origin.x + b.size.width * x, b.center().y);
    cx.simulate_click(at, Modifiers::none());
}

/// Clicks the input of a field, selects its text and types `text`.
fn fill_field(cx: &mut VisualTestContext, selector: &'static str, text: &str) {
    click(cx, selector);
    cx.simulate_keystrokes("secondary-a");
    cx.simulate_input(text);
}

/// A double click on an element whose selector is made at run time.
fn double_click_dynamic(cx: &mut VisualTestContext, selector: String) {
    double_click(cx, selector.leak());
}

/// Opens the window with no saved profile. It does not connect.
fn open_empty(cx: &mut TestAppContext) -> (VisualTestContext, Entity<Navigator>) {
    open_empty_with(cx, Vec::new())
}

/// `open_empty` with these saved pane widths (design pixels, left and right).
fn open_empty_with(
    cx: &mut TestAppContext,
    pane_widths: Vec<f32>,
) -> (VisualTestContext, Entity<Navigator>) {
    cx.executor().allow_parking();
    keyring_core::set_default_store(keyring_core::mock::Store::new().expect("mock keyring"));
    cx.update(|cx| {
        gpui_kit::init(cx);
        super::init(cx);
    });
    let mut settings = Settings {
        profiles: Vec::new(),
        ..Settings::default()
    };
    settings.ui.check_updates = false;
    settings.ui.pane_widths = pane_widths;
    open_load(
        cx,
        Load {
            settings,
            notice: None,
            read_only: false,
        },
    )
}

/// The first thing a user does: make a connection in the sheet, change it, connect, and use it.
/// Every step is a click or a key in the window. One window, with a real broker.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn a_connection_is_made_in_the_sheet_edited_saved_and_used_with_the_broker(
    cx: &mut TestAppContext,
) {
    use navigator_core::net::Transport;
    let (mut cx, nav) = open_empty(cx);
    let cx = &mut cx;
    // The empty window offers "New connection…". The sheet has the focus in the name field.
    click(cx, "new-connection");
    // The sheet slides in from the right. Its buttons have their place after the slide: a
    // click on a button that is still partly outside the window misses it.
    settle_dialog(cx);
    assert_eq!(sheet_probe(cx, &nav).0, Some("name"));
    let name = format!("e2e-{}", rid());
    fill_field(cx, "field:name", &name);
    fill_field(cx, "field:port", "18830");
    // The segments are TLS, WSS, TCP and WS: TCP is the third one.
    click(cx, "transport-TCP");
    click(cx, "sheet-save");
    cx.run_until_parked();
    let saved = nav.read_with(cx, |v, _| v.settings.profiles.clone());
    assert_eq!(saved.len(), 1, "the profile is not saved");
    assert_eq!(
        (saved[0].name.as_str(), saved[0].port, saved[0].transport),
        (name.as_str(), 18830, Transport::Tcp)
    );
    assert!(
        !cx.update(|w, cx| w.has_active_sheet(cx)),
        "Save did not close the sheet"
    );

    // Edit the saved profile: the connection menu, "Edit…" (the third item from the end).
    click(cx, "connection-menu");
    cx.run_until_parked();
    cx.simulate_keystrokes("end up up enter");
    settle_dialog(cx);
    let renamed = format!("{name}-b");
    fill_field(cx, "field:name", &renamed);
    click(cx, "sheet-save");
    cx.run_until_parked();
    let saved = nav.read_with(cx, |v, _| v.settings.profiles.clone());
    assert_eq!(saved.len(), 1, "the edit made a second profile");
    assert_eq!(saved[0].name, renamed);

    // Connect, subscribe and publish with the saved profile.
    click(cx, "connect");
    wait(cx, "the connection", |cx| {
        nav.read_with(cx, |v, _| v.status.state == ConnState::Connected)
    });
    // A new profile subscribes to `#`: remove that row (its menu, the last item) first, so the
    // test sees only its own topic on the shared broker.
    draw_twice(cx);
    click(cx, sub_row_menu("#"));
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_keystrokes("end enter");
    wait(cx, "the removal of #", |cx| {
        nav.read_with(cx, |v, _| v.subs.rows.iter().all(|s| &*s.filter != "#"))
    });
    let topic = format!("e2e/{}", rid());
    subscribe(cx, &nav, &topic);
    let text = format!("t-{}", rid());
    publish(cx, &topic, &text, true);
    wait(cx, &format!("Received row {text:?}"), |cx| {
        nav.read_with(cx, |v, _| {
            rows(v).contains(&(Direction::Received, topic.clone(), text.clone()))
        })
    });
}

/// A successful TLS connect with the test CA, and a successful password connect, both made in
/// the connection sheet by clicks and keys.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn the_sheet_connects_with_tls_and_the_test_ca_and_with_a_password(cx: &mut TestAppContext) {
    let ca =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/broker/certs/ca.crt");
    assert!(ca.is_file(), "no {ca:?}: run tests/broker/up.sh");
    let (mut cx, nav) = open_empty(cx);
    let cx = &mut cx;
    let connected = |cx: &mut VisualTestContext, port: u16, transport: Transport| {
        wait(cx, "the connection", |cx| {
            nav.read_with(cx, |v, _| v.status.state == ConnState::Connected)
        });
        nav.read_with(cx, |v, _| {
            let p = v.profile.as_ref().expect("profile");
            assert_eq!((p.port, p.transport), (port, transport));
        });
    };
    let fill_address = |cx: &mut VisualTestContext, port: &str| {
        settle_dialog(cx);
        fill_field(cx, "field:name", &format!("e2e-{}", rid()));
        fill_field(cx, "field:host", "localhost");
        fill_field(cx, "field:port", port);
    };

    // TLS is the default of a new connection.
    click(cx, "new-connection");
    fill_address(cx, "18832");
    click(cx, "ca-pick");
    cx.simulate_path_prompt_response(|_| Some(vec![ca.clone()]));
    cx.run_until_parked();
    settle_dialog(cx);
    click(cx, "sheet-save-connect");
    connected(cx, 18832, Transport::Tls);

    click(cx, "connect");
    wait(cx, "the disconnect", |cx| {
        nav.read_with(cx, |v, _| v.status.state == ConnState::Disconnected)
    });
    cx.simulate_keystrokes("secondary-n");
    fill_address(cx, "18831");
    click(cx, "transport-TCP");
    fill_field(cx, "field:username", "test");
    fill_field(cx, "field:password", "test-pass");
    click(cx, "sheet-save-connect");
    connected(cx, 18831, Transport::Tcp);
}

/// A hand-written MQTT Explorer file in a new folder, with a password that must not come along.
#[cfg(feature = "broker-tests")]
fn explorer_file(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("nav-explorer-{}", rid()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("settings.json");
    let json = format!(
        r#"{{"ConnectionManager_connections": {{
            "a": {{"type":"mqtt","protocol":"mqtt","name":"{name}","host":"localhost",
                   "port":18831,"username":"test","password":"not-imported",
                   "subscriptions":[]}},
            "b": {{"type":"mqtt","protocol":"mqtt","name":"{name}-z","host":"localhost",
                   "port":18830,"subscriptions":[]}}
        }}}}"#
    );
    std::fs::write(&path, json).expect("write the file");
    path
}

/// Clicks "Import" in the sheet and chooses the MQTT Explorer item with the keyboard.
#[cfg(feature = "broker-tests")]
fn import_from_explorer(cx: &mut VisualTestContext) {
    click(cx, "sheet-import");
    settle_dialog(cx);
    cx.simulate_keystrokes("down down enter");
    settle_dialog(cx);
}

/// The file at a known place: the dialog asks, the import shows the first connection with a user
/// name, the user types the password, and the connection works with the broker.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn a_found_mqtt_explorer_file_is_imported_and_the_typed_password_connects(cx: &mut TestAppContext) {
    let name = format!("imp-{}", rid());
    let file = explorer_file(&name);
    let (mut cx, nav) = open_empty(cx);
    let cx = &mut cx;
    nav.update(cx, |v, _| v.explorer_paths = Some(vec![file.clone()]));
    let count = |cx: &mut VisualTestContext| nav.read_with(cx, |v, _| v.settings.profiles.len());
    let hint = |cx: &mut VisualTestContext| {
        let sheet = open_sheet(cx, &nav);
        sheet.read_with(cx, |s, _| s.password_hint())
    };

    click(cx, "new-connection");
    settle_dialog(cx);
    import_from_explorer(cx);
    wait(cx, "the question", |cx| {
        draw_twice(cx);
        cx.debug_bounds("explorer-path").is_some()
    });
    // Cancel has the focus: Enter imports nothing.
    settle_dialog(cx);
    press(cx, "enter");
    settle_dialog(cx);
    assert!(cx.debug_bounds("explorer-path").is_none());
    assert_eq!(count(cx), 0);

    import_from_explorer(cx);
    wait(cx, "the question", |cx| {
        draw_twice(cx);
        cx.debug_bounds("explorer-path").is_some()
    });
    settle_dialog(cx);
    // Tab from Cancel past "Choose file…" to Import: Enter runs the button.
    cx.simulate_keystrokes("tab tab");
    press(cx, "enter");
    wait(cx, "the import", |cx| count(cx) == 2);
    settle_dialog(cx);
    let (focused, _, _, title) = sheet_probe(cx, &nav);
    assert_eq!((focused, title), (Some("password"), format!("Edit {name}")));
    assert_eq!(hint(cx), "Type the password");
    assert!(cx.debug_bounds("clear-password").is_none());

    cx.simulate_input("test-pass");
    click(cx, "sheet-save-connect");
    wait(cx, "the connection", |cx| {
        nav.read_with(cx, |v, _| v.status.state == ConnState::Connected)
    });
    // The saved connection has the usual hint and the box again.
    settle_dialog(cx);
    click(cx, "connection-menu");
    cx.run_until_parked();
    cx.simulate_keystrokes("end up up enter");
    settle_dialog(cx);
    assert_eq!(sheet_probe(cx, &nav).3, format!("Edit {name}"));
    assert_eq!(hint(cx), "Empty: keep the saved password");
    assert!(cx.debug_bounds("clear-password").is_some());
    // The imported connection with no user name has no saved password either. It is the row
    // above this one in the list.
    let other: &'static str = nav
        .read_with(cx, |v, _| {
            let p = v.settings.profiles.iter().find(|p| p.name != name);
            format!("profile-row-{}", p.expect("the other connection").id)
        })
        .leak();
    click(cx, other);
    settle_dialog(cx);
    assert_eq!(sheet_probe(cx, &nav).3, format!("Edit {name}-z"));
    assert_eq!(hint(cx), "Type the password");
    assert!(cx.debug_bounds("clear-password").is_none());
    std::fs::remove_dir_all(file.parent().expect("dir")).expect("remove");
}

/// "Choose file…" and the file picker. A draft with changes stays as it is, also when the change
/// is a wrong number that reads as the saved value.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn an_import_keeps_a_changed_draft_and_choose_file_opens_the_picker(cx: &mut TestAppContext) {
    let name = format!("imp-{}", rid());
    let file = explorer_file(&name);
    let (mut cx, nav) = open_empty(cx);
    let cx = &mut cx;
    nav.update(cx, |v, _| v.explorer_paths = Some(vec![file.clone()]));
    let count = |cx: &mut VisualTestContext| nav.read_with(cx, |v, _| v.settings.profiles.len());
    let pick = |cx: &mut VisualTestContext, want: usize| {
        let file = file.clone();
        cx.simulate_path_prompt_response(move |_| Some(vec![file]));
        wait(cx, "the import", |cx| count(cx) == want);
        settle_dialog(cx);
    };

    // A tall window: the keep alive field is in view without a scroll.
    cx.simulate_resize(gpui_kit::size(gpui_kit::px(1200.), gpui_kit::px(1600.)));
    // A new connection with a keep alive of 0, saved.
    click(cx, "new-connection");
    settle_dialog(cx);
    fill_field(cx, "field:name", "mine");
    click(cx, "sheet-advanced");
    settle_dialog(cx);
    fill_field(cx, "field:keepalive", "0");
    click(cx, "sheet-save");
    cx.run_until_parked();
    settle_dialog(cx);
    click(cx, "connection-menu");
    cx.run_until_parked();
    cx.simulate_keystrokes("end up up enter");
    settle_dialog(cx);
    click(cx, "sheet-advanced");
    settle_dialog(cx);
    // "x" reads as 0, the saved value.
    fill_field(cx, "field:keepalive", "x");

    import_from_explorer(cx);
    wait(cx, "the question", |cx| {
        draw_twice(cx);
        cx.debug_bounds("explorer-choose").is_some()
    });
    settle_dialog(cx);
    click(cx, "explorer-choose");
    cx.run_until_parked();
    pick(cx, 3);
    assert_eq!(sheet_probe(cx, &nav).3, "Edit mine");

    // No known file: the picker opens at once. A second import gives new names.
    nav.update(cx, |v, _| v.explorer_paths = Some(Vec::new()));
    fill_field(cx, "field:name", "changed");
    import_from_explorer(cx);
    assert!(cx.debug_bounds("explorer-path").is_none());
    pick(cx, 5);
    assert_eq!(sheet_probe(cx, &nav).3, "Edit mine");
    let names: Vec<String> = nav.read_with(cx, |v, _| {
        v.settings.profiles.iter().map(|p| p.name.clone()).collect()
    });
    assert!(names.contains(&format!("{name} (2)")), "{names:?}");

    // Export: the home folder lookup runs in the background, then the save picker opens.
    let out = file.with_file_name("export.json");
    click(cx, "sheet-export");
    wait(cx, "the save picker", |cx| cx.did_prompt_for_new_path());
    let target = out.clone();
    cx.simulate_new_path_selection(move |_| Some(target));
    wait(cx, "the export file", |_| out.exists());
    let text = std::fs::read_to_string(&out).expect("read the export");
    assert!(text.contains(&format!("{name} (2)")), "{text}");
    std::fs::remove_dir_all(file.parent().expect("dir")).expect("remove");
}

/// Follow with real messages: a scroll at the top keeps it on, a scroll down turns it off and
/// shows "Jump to newest", a pause keeps its state, and a click on the button returns to the top.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn the_wheel_turns_follow_off_a_pause_keeps_it_and_jump_to_newest_turns_it_on(
    cx: &mut TestAppContext,
) {
    let (mut cx, nav) = start(cx);
    let cx = &mut cx;
    let root = format!("fw/{}", rid());
    subscribe(cx, &nav, &format!("{root}/#"));
    click_at(cx, "view-switch", 0.25);
    draw_twice(cx);
    let send = |cx: &mut VisualTestContext, n: usize| {
        let want = nav.read_with(cx, |v, _| v.store.list_len()) + n;
        for _ in 0..n {
            send_to(cx, &nav, &format!("{root}/a"));
        }
        wait(cx, "the messages", |cx| {
            nav.read_with(cx, |v, _| v.store.list_len() >= want)
        });
        draw_twice(cx);
    };
    // A positive `dy` is a wheel up (towards the top).
    let wheel = |cx: &mut VisualTestContext, dy: f32| {
        let at = cx.debug_bounds("centre-pane").expect("centre").center();
        cx.simulate_event(gpui_kit::ScrollEvent {
            position: at,
            delta: gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(dy))),
            ..Default::default()
        });
        draw_twice(cx);
    };
    let top = |cx: &mut VisualTestContext| {
        nav.read_with(cx, |v, _| {
            f32::from(v.list_scroll.0.borrow().base_handle.offset().y)
        })
    };
    let follow = |cx: &mut VisualTestContext| {
        let on = nav.read_with(cx, |v, _| v.follow.on);
        (on, cx.debug_bounds("jump-to-newest").is_some())
    };
    let new = |cx: &mut VisualTestContext| nav.read_with(cx, |v, _| v.store.watched_new());
    send(cx, 60);

    wheel(cx, 300.);
    assert_eq!(follow(cx), (true, false), "a scroll at the top");
    // A pause keeps Follow on. After the pause the list is at its top again.
    click(cx, "pause");
    draw_twice(cx);
    wheel(cx, -300.);
    assert!(top(cx) < 0., "the list did not scroll in the pause");
    assert_eq!(follow(cx), (true, false), "a scroll in a pause");
    click(cx, "pause");
    draw_twice(cx);
    assert_eq!((follow(cx), top(cx)), ((true, false), 0.));

    wheel(cx, -300.);
    assert_eq!(follow(cx), (false, true));
    send(cx, 3);
    assert_eq!(new(cx), 3);
    let at = top(cx);
    assert!(at < 0., "the new rows moved the list to the top");
    wheel(cx, -100.);
    assert!(top(cx) < at, "the second scroll did not move");
    assert_eq!(new(cx), 3, "the second scroll started the count again");
    // A pause keeps Follow off. The button hides for the time of the pause.
    click(cx, "pause");
    draw_twice(cx);
    wheel(cx, 10_000.);
    assert_eq!(top(cx), 0.);
    assert_eq!(follow(cx), (false, false));
    click(cx, "pause");
    draw_twice(cx);
    assert_eq!(follow(cx), (false, true));
    wheel(cx, -300.);
    assert!(top(cx) < 0.);

    click(cx, "jump-to-newest");
    draw_twice(cx);
    assert_eq!((follow(cx), top(cx)), ((true, false), 0.));
}

/// A wrong subscription filter: Enter shows the error under the input and adds no row. It needs
/// no broker.
#[gpui_kit::test]
fn enter_on_a_wrong_filter_shows_the_error_and_adds_no_row(cx: &mut TestAppContext) {
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    click(cx, "topic-filter");
    cx.simulate_input("a/#/b");
    // Not `simulate_keystrokes`: it sends Enter also as text to the input. The text change then
    // clears the error. On Linux and Windows a real key press of Enter has no text.
    press(cx, "enter");
    draw_twice(cx);
    assert!(cx.debug_bounds("sub-error").is_some(), "no error text");
    nav.read_with(cx, |v, c| {
        assert!(v.subs.rows.is_empty());
        assert_eq!(v.sub_input.read(c).value(), "a/#/b");
    });
}

/// The view switch, the filter, the details tabs and the decoder, all by click and key, with
/// messages that come from the broker. One window, with a real broker.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn the_view_switch_the_filter_the_details_tabs_and_the_decoder_work_with_broker_messages(
    cx: &mut TestAppContext,
) {
    use super::details::DetailTab;
    let (mut cx, nav) = start(cx);
    let cx = &mut cx;
    // Topics with one level, so that both rows of the tree show without a click to open a parent.
    let (json_topic, plain_topic) = (format!("j{}", rid()), format!("p{}", rid()));
    let json = r#"{"a":1,"b":[true,null]}"#;
    subscribe(cx, &nav, &json_topic);
    subscribe(cx, &nav, &plain_topic);
    publish(cx, &json_topic, json, true);
    publish(cx, &plain_topic, "hello", false);
    wait(cx, "both Received rows", |cx| {
        nav.read_with(cx, |v, _| {
            let r = rows(v);
            r.contains(&(Direction::Received, json_topic.clone(), json.into()))
                && r.contains(&(Direction::Received, plain_topic.clone(), "hello".into()))
        })
    });

    // The window starts in the Tree view. The first segment of the switch is Messages. The
    // filter of the Messages view searches the payload too.
    assert_eq!(nav.read_with(cx, |v, _| v.view), View::Tree);
    click_at(cx, "view-switch", 0.25);
    draw_twice(cx);
    assert_eq!(nav.read_with(cx, |v, _| v.view), View::Messages);
    click(cx, "filter");
    cx.simulate_input("hello");
    wait(cx, "the filtered list", |cx| {
        nav.read_with(cx, |v, _| {
            let r = rows(v);
            !r.is_empty() && r.iter().all(|(_, _, p)| p == "hello")
        })
    });
    click(cx, "filter");
    cx.simulate_keystrokes("secondary-a backspace");
    wait(cx, "the whole list", |cx| {
        nav.read_with(cx, |v, _| rows(v).iter().any(|(_, t, _)| *t == json_topic))
    });

    // The Tree view: the switch is the second segment. The filter of the tree searches topics.
    click_at(cx, "view-switch", 0.75);
    draw_twice(cx);
    assert_eq!(nav.read_with(cx, |v, _| v.view), View::Tree);
    let topics = tree_topics(cx, &nav);
    assert!(
        topics.contains(&json_topic) && topics.contains(&plain_topic),
        "{topics:?}"
    );
    click(cx, "filter");
    cx.simulate_input(&plain_topic);
    wait(cx, "the filtered tree", |cx| {
        draw_twice(cx);
        tree_topics(cx, &nav) == [plain_topic.clone()]
    });
    click(cx, "filter");
    cx.simulate_keystrokes("secondary-a backspace");
    wait(cx, "the whole tree", |cx| {
        draw_twice(cx);
        tree_topics(cx, &nav).len() == 2
    });

    // A double click on a row opens the details pane. JSON shows formatted.
    let id = nav.read_with(cx, |v, _| v.store.find(&json_topic).expect("topic"));
    double_click_dynamic(cx, format!("tree-{}", super::node_key(id)));
    wait(cx, "the formatted JSON", |cx| {
        nav.read_with(cx, |v, cx| v.pane.read(cx).insp.full.contains('\n'))
    });
    let full = nav.read_with(cx, |v, cx| v.pane.read(cx).insp.full.clone());
    assert!(full.contains("\"a\": 1"), "{full:?}");

    // The decoder, from the palette: Hex shows the bytes, and Auto returns to the JSON text.
    for (command, want) in [("Decoder: Hex", "7b 22 61"), ("Decoder: Auto", "\"a\": 1")] {
        cx.simulate_keystrokes("secondary-k");
        cx.run_until_parked();
        draw_twice(cx);
        cx.simulate_input(command);
        cx.simulate_keystrokes("enter");
        wait(cx, command, |cx| {
            nav.read_with(cx, |v, cx| v.pane.read(cx).insp.full.contains(want))
        });
    }

    // The tabs: History lists the message, Message goes back to the text.
    click(cx, "tab-history");
    cx.run_until_parked();
    draw_twice(cx);
    let tab = |cx: &mut VisualTestContext| nav.read_with(cx, |v, c| v.pane.read(c).insp.tab);
    assert!(
        tab(cx) == DetailTab::History,
        "the History tab is not shown"
    );
    let seq = nav.read_with(cx, |v, _| {
        v.store.history_seq(id).next().expect("history").0
    });
    assert!(
        cx.debug_bounds(format!("hist-{seq}").leak()).is_some(),
        "no History row"
    );
    click(cx, "tab-message");
    draw_twice(cx);
    assert!(tab(cx) == DetailTab::Value, "the Message tab is not shown");
}

/// Types a topic and a payload into the open composer. The shortcut puts the focus in the topic
/// while it is empty, and in the payload after that: then Shift+Tab goes back to the topic.
/// Tab moves the focus from the topic to the payload.
fn compose_in_open_composer(cx: &mut VisualTestContext, topic: &str, text: &str, first: bool) {
    cx.simulate_keystrokes("secondary-shift-n");
    if !first {
        cx.simulate_keystrokes("shift-tab");
    }
    cx.simulate_keystrokes("secondary-a");
    cx.simulate_input(topic);
    cx.simulate_keystrokes("tab secondary-a");
    if text.is_empty() {
        cx.simulate_keystrokes("backspace");
    }
    cx.simulate_input(text);
}

/// The QoS and the retain flag of the Sent rows of `topic`, with the payload.
#[cfg(feature = "broker-tests")]
fn sent_rows(
    cx: &mut VisualTestContext,
    nav: &Entity<Navigator>,
    topic: &str,
) -> Vec<(navigator_core::Qos, bool, Vec<u8>)> {
    nav.read_with(cx, |v, _| {
        (0..v.store.list_len())
            .filter_map(|i| match v.store.list_row(i)? {
                RowView::Message {
                    topic: t,
                    msg,
                    direction: Direction::Sent,
                    ..
                } if t == topic => Some((msg.qos, msg.retain, msg.payload.to_vec())),
                _ => None,
            })
            .collect()
    })
}

/// The composer with a hex payload, a JSON payload and a QoS 1 retained message, and then the
/// connection errors that the user sees in the title bar: a wrong password and a TLS server that
/// the app does not trust. One window, with a real broker (18830, 18831 and 18836).
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn the_composer_sends_hex_json_and_a_retained_qos_1_message_and_a_failed_connect_shows_its_text(
    cx: &mut TestAppContext,
) {
    use crate::composer::PayloadMode;
    use navigator_core::Qos;
    let (mut cx, nav) = start(cx);
    let cx = &mut cx;
    let topic = format!("c/{}", rid());
    subscribe(cx, &nav, &topic);
    let mode = |cx: &mut VisualTestContext| nav.read_with(cx, |v, c| v.comp.read(c).mode);

    // Hex mode (the second segment), QoS 1 (the second segment) and Retain.
    cx.simulate_keystrokes("secondary-shift-n");
    click_at(cx, "payload-mode", 0.5);
    assert!(mode(cx) == PayloadMode::Hex);
    click_at(cx, "qos", 0.75);
    click(cx, "retain");
    compose_in_open_composer(cx, &topic, "48 69", true);
    click(cx, "send");
    wait(cx, "the hex message", |cx| {
        nav.read_with(cx, |v, _| {
            rows(v).contains(&(Direction::Received, topic.clone(), "Hi".into()))
        })
    });
    assert_eq!(
        sent_rows(cx, &nav, &topic),
        [(Qos::AtLeastOnce, true, b"Hi".to_vec())]
    );

    // JSON mode (the third segment): valid JSON shows no warning, and the text goes out as it is.
    click_at(cx, "payload-mode", 5. / 6.);
    assert!(mode(cx) == PayloadMode::Json);
    compose_in_open_composer(cx, &topic, r#"{"x":1}"#, false);
    // The check runs in the background: the warning for the old text goes away.
    wait(cx, "the JSON check", |cx| {
        draw_twice(cx);
        cx.debug_bounds("json-warning").is_none()
    });
    click(cx, "send");
    wait(cx, "the JSON message", |cx| {
        nav.read_with(cx, |v, _| {
            rows(v).contains(&(Direction::Received, topic.clone(), r#"{"x":1}"#.into()))
        })
    });

    // Clear the retained message with an empty retained payload (Text mode).
    click_at(cx, "payload-mode", 1. / 6.);
    compose_in_open_composer(cx, &topic, "", false);
    click(cx, "send");
    wait(cx, "the clear", |cx| {
        sent_rows(cx, &nav, &topic).iter().any(|r| r.2.is_empty())
    });

    // A wrong password: the connection sheet of the profile, the username and a wrong password.
    click(cx, "connect");
    wait(cx, "disconnect", |cx| {
        nav.read_with(cx, |v, _| v.status.state == ConnState::Disconnected)
    });
    click(cx, "connection-menu");
    cx.run_until_parked();
    cx.simulate_keystrokes("end up up enter");
    settle_dialog(cx);
    fill_field(cx, "field:port", "18831");
    fill_field(cx, "field:username", "test");
    cx.simulate_keystrokes("tab");
    cx.simulate_input("wrong-pass");
    click(cx, "sheet-save-connect");
    wait(cx, "the failed connection", |cx| {
        nav.read_with(cx, |v, _| matches!(v.status.state, ConnState::Failed(_)))
    });
    let text = nav.read_with(cx, |v, _| v.state_text());
    assert_eq!(
        text,
        "Disconnected: The broker rejected the connection: this client is not authorized."
    );

    // A TLS server that the app does not trust (the test CA is not a root of the system).
    click(cx, "connection-menu");
    cx.run_until_parked();
    cx.simulate_keystrokes("end up up enter");
    settle_dialog(cx);
    click(cx, "transport-TLS");
    fill_field(cx, "field:port", "18836");
    click(cx, "sheet-save-connect");
    wait(cx, "the TLS failure", |cx| {
        nav.read_with(cx, |v, _| {
            matches!(v.status.state, ConnState::Failed(_))
                && v.profile.as_ref().is_some_and(|p| p.port == 18836)
        })
    });
    let text = nav.read_with(cx, |v, _| v.state_text());
    assert!(
        text.starts_with("Disconnected: The server certificate is not trusted."),
        "{text:?}"
    );
}

/// The Received rows with the row number and the retain flag: (row, topic, payload, retain).
#[cfg(feature = "broker-tests")]
fn received_flags(
    cx: &mut VisualTestContext,
    nav: &Entity<Navigator>,
) -> Vec<(u64, String, String, bool)> {
    nav.read_with(cx, |v, _| {
        (0..v.store.list_len())
            .filter_map(|i| match v.store.list_row(i)? {
                RowView::Message {
                    id,
                    topic,
                    msg,
                    direction: Direction::Received,
                    ..
                } => Some((
                    id.0,
                    topic.to_string(),
                    String::from_utf8_lossy(&msg.payload).into_owned(),
                    msg.retain,
                )),
                _ => None,
            })
            .collect()
    })
}

/// Clicks Disconnect and Connect. The app subscribes again, so the broker sends what it keeps.
/// Returns the messages of the new connection, sorted: (topic, payload, retain). `control` is a
/// topic that always has a retained message: its arrival shows that the broker sent its messages.
#[cfg(feature = "broker-tests")]
fn kept_after_reconnect(
    cx: &mut VisualTestContext,
    nav: &Entity<Navigator>,
    control: &str,
) -> Vec<(String, String, bool)> {
    let old: Vec<u64> = received_flags(cx, nav).into_iter().map(|r| r.0).collect();
    for state in [ConnState::Disconnected, ConnState::Connected] {
        click(cx, "connect");
        wait(cx, "the new connection state", |cx| {
            nav.read_with(cx, |v, _| v.status.state == state)
        });
    }
    let new = |cx: &mut VisualTestContext| {
        let mut rows: Vec<_> = received_flags(cx, nav)
            .into_iter()
            .filter(|r| !old.contains(&r.0))
            .map(|r| (r.1, r.2, r.3))
            .collect();
        rows.sort();
        rows
    };
    wait(cx, "the retained control message", |cx| {
        new(cx).iter().any(|r| r.0 == control)
    });
    // The control can arrive first. Give the other messages time.
    pass_time(cx, Duration::from_millis(500));
    new(cx)
}

/// Types a message in the open composer and clicks Publish. The switches keep their state.
#[cfg(feature = "broker-tests")]
fn send_composed(cx: &mut VisualTestContext, topic: &str, text: &str, first: bool) {
    compose_in_open_composer(cx, topic, text, first);
    click(cx, "send");
}

/// Waits for a live copy (no retain flag) of a message of `topic`.
#[cfg(feature = "broker-tests")]
fn wait_live(cx: &mut VisualTestContext, nav: &Entity<Navigator>, topic: &str, text: &str) {
    wait(cx, &format!("live message {text:?}"), |cx| {
        received_flags(cx, nav)
            .iter()
            .any(|r| r.1 == topic && r.2 == text && !r.3)
    });
}

/// Connects, and publishes "one" and a control message with Retain and QoS 1. Nothing is
/// subscribed, so nothing comes back. Then it subscribes to both topics: it clicks the filter
/// input, types the filter and presses Enter. Both messages come with the retain flag.
/// Returns the window, the topic and the control topic. Retain and QoS 1 stay on.
#[cfg(feature = "broker-tests")]
fn start_with_retained(
    cx: &mut TestAppContext,
) -> (VisualTestContext, Entity<Navigator>, String, String) {
    use navigator_core::Qos;
    let (mut window, nav) = start(cx);
    let cx = &mut window;
    let root = format!("rl/{}", rid());
    let (topic, control) = (format!("{root}/a"), format!("{root}/z"));
    cx.simulate_keystrokes("secondary-shift-n");
    click_at(cx, "qos", 0.75);
    click(cx, "retain");
    send_composed(cx, &topic, "one", true);
    send_composed(cx, &control, "control", false);
    wait(cx, "the sent rows", |cx| {
        sent_rows(cx, &nav, &topic) == [(Qos::AtLeastOnce, true, b"one".to_vec())]
            && sent_rows(cx, &nav, &control) == [(Qos::AtLeastOnce, true, b"control".to_vec())]
    });
    assert_eq!(received_flags(cx, &nav), []);

    click(cx, "topic-filter");
    cx.simulate_input(&format!("{root}/#"));
    cx.simulate_keystrokes("enter");
    wait(cx, "the retained messages", |cx| {
        received_flags(cx, &nav).len() == 2
    });
    let mut got: Vec<_> = received_flags(cx, &nav)
        .into_iter()
        .map(|r| (r.1, r.2, r.3))
        .collect();
    got.sort();
    assert_eq!(got, [kept(&topic, "one"), kept(&control, "control")]);
    (window, nav, topic, control)
}

/// A message that the broker kept: it has the retain flag.
#[cfg(feature = "broker-tests")]
fn kept(topic: &str, text: &str) -> (String, String, bool) {
    (topic.to_owned(), text.to_owned(), true)
}

/// Clears the topics at the broker with the composer. Retain and QoS 1 must be on.
#[cfg(feature = "broker-tests")]
fn clear_kept(cx: &mut VisualTestContext, nav: &Entity<Navigator>, topics: &[&str]) {
    for topic in topics {
        send_composed(cx, topic, "", false);
        wait_live(cx, nav, topic, "");
    }
}

/// The broker keeps one message for each topic: the newest one with Retain. It sends it to a
/// later subscription and again after a reconnect. A message without Retain arrives live, and the
/// broker still keeps the old one. An empty message with Retain clears the topic.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn the_broker_keeps_the_newest_retained_message_until_an_empty_one_clears_it(
    cx: &mut TestAppContext,
) {
    let (mut cx, nav, topic, control) = start_with_retained(cx);
    let cx = &mut cx;
    let want = |text| [kept(&topic, text), kept(&control, "control")];
    assert_eq!(kept_after_reconnect(cx, &nav, &control), want("one"));
    // Without Retain.
    click(cx, "retain");
    send_composed(cx, &topic, "live", false);
    wait_live(cx, &nav, &topic, "live");
    assert_eq!(kept_after_reconnect(cx, &nav, &control), want("one"));
    // With Retain again: the second message replaces the first.
    click(cx, "retain");
    send_composed(cx, &topic, "two", false);
    wait_live(cx, &nav, &topic, "two");
    assert_eq!(kept_after_reconnect(cx, &nav, &control), want("two"));
    clear_kept(cx, &nav, &[&topic]);
    assert_eq!(
        kept_after_reconnect(cx, &nav, &control),
        [kept(&control, "control")]
    );
    clear_kept(cx, &nav, &[&control]);
}

/// "Delete retained message…" in the `⋯` menu of the details pane, for a message that the broker keeps:
/// after the confirmation the broker keeps nothing for the topic.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn clear_retained_in_the_details_menu_clears_the_topic_at_the_broker(cx: &mut TestAppContext) {
    let (mut cx, nav, topic, control) = start_with_retained(cx);
    let cx = &mut cx;
    // The Messages view is the first segment. A click on the message opens it in the pane.
    click_at(cx, "view-switch", 0.25);
    draw_twice(cx);
    let row = received_flags(cx, &nav)
        .into_iter()
        .find(|r| r.1 == topic)
        .expect("a row of the topic")
        .0;
    click(cx, Box::leak(format!("msg-{row}").into_boxed_str()));
    wait(cx, "the message in the pane", |cx| {
        draw_twice(cx);
        cx.debug_bounds("details-more").is_some()
            && nav.read_with(cx, |v, cx| v.pane.read(cx).insp.full == "one")
    });
    click(cx, "details-more");
    cx.run_until_parked();
    draw_twice(cx);
    // "Delete retained message…" is the last item.
    cx.simulate_keystrokes("end enter");
    cx.run_until_parked();
    draw_twice(cx);
    // Cancel has the focus. Tab goes to "Delete from broker".
    cx.simulate_keystrokes("tab");
    press(cx, "enter");
    settle_dialog(cx);
    wait_live(cx, &nav, &topic, "");
    assert_eq!(
        kept_after_reconnect(cx, &nav, &control),
        [kept(&control, "control")]
    );
    clear_kept(cx, &nav, &[&control]);
}

/// Connects to `port`, subscribes below a new root and publishes "v" with Retain and QoS 1 to
/// each leaf below `<root>/x` and to the sibling `<root>/xy`. Then it selects `<root>/x` in the
/// Tree. Retain and QoS 1 stay on. Returns the window, `<root>/x` and `<root>/xy`.
#[cfg(feature = "broker-tests")]
fn start_below(
    cx: &mut TestAppContext,
    port: u16,
    leaves: &[String],
) -> (VisualTestContext, Entity<Navigator>, String, String) {
    let (mut window, nav) = start_on(cx, port, port == 18860);
    let cx = &mut window;
    let root = format!("rd{}", rid());
    let (branch, sibling) = (format!("{root}/x"), format!("{root}/xy"));
    subscribe(cx, &nav, &format!("{root}/#"));
    cx.simulate_keystrokes("secondary-shift-n");
    click_at(cx, "qos", 0.75);
    click(cx, "retain");
    let topics = leaves.iter().map(|l| format!("{branch}/{l}"));
    for (i, topic) in topics.chain([sibling.clone()]).enumerate() {
        send_composed(cx, &topic, "v", i == 0);
        wait_live(cx, &nav, &topic, "v");
    }
    click_at(cx, "view-switch", 0.75);
    draw_twice(cx);
    let key = key_of(cx, &nav, &root);
    double_click_dynamic(cx, format!("tree-{key}"));
    draw_twice(cx);
    let key = key_of(cx, &nav, &branch);
    click(cx, format!("tree-{key}").leak());
    draw_twice(cx);
    (window, nav, branch, sibling)
}

/// "Delete retained below…", the last item of the header "⋯" menu.
#[cfg(feature = "broker-tests")]
fn choose_delete_below(cx: &mut VisualTestContext) {
    click(cx, "message-actions");
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_keystrokes("up enter");
    cx.run_until_parked();
    draw_twice(cx);
}

#[cfg(feature = "broker-tests")]
fn sent_count(cx: &mut VisualTestContext, nav: &Entity<Navigator>) -> usize {
    nav.read_with(cx, |v, _| {
        rows(v).iter().filter(|r| r.0 == Direction::Sent).count()
    })
}

/// The header menu deletes the retained messages strictly below the selected topic. The broker
/// keeps the sibling with the same prefix, also after "Clear local messages…". The delete adds
/// no row to the message list.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn delete_below_clears_the_retained_messages_at_the_broker_only_below(cx: &mut TestAppContext) {
    let leaves = ["1", "2/s", "3"].map(str::to_owned);
    let (mut cx, nav, _, sibling) = start_below(cx, 18830, &leaves);
    let cx = &mut cx;
    click(cx, "retained-only");
    draw_twice(cx);
    let sent = sent_count(cx, &nav);
    let actions = nav.read_with(cx, |v, _| v.actions_focus.clone());
    // Cancel has the focus: Enter keeps everything, and so does Escape.
    for key in ["escape", "enter"] {
        choose_delete_below(cx);
        assert!(cx.debug_bounds("delete-below-3").is_some(), "no question");
        settle_dialog(cx);
        press(cx, key);
        settle_dialog(cx);
        assert!(!cx.update(|w, cx| w.has_active_dialog(cx)), "{key}");
        assert!(cx.update(|w, _| actions.is_focused(w)), "{key}: no focus");
        assert!(nav.read_with(cx, |v, _| v.clear_batch.is_none()));
    }
    let notes = cx.update(|w, cx| w.notifications(cx).len());
    choose_delete_below(cx);
    confirm_question(cx);
    wait(cx, "the result of the delete", |cx| {
        nav.read_with(cx, |v, _| v.clear_batch.is_none())
            && cx.update(|w, cx| w.notifications(cx).len()) > notes
    });
    // The test profile uses the default protocol.
    let want = nav.read_with(cx, |v, _| match v.conn_protocol {
        navigator_core::net::Protocol::V311 => "The broker acknowledged 3 delete requests.",
        navigator_core::net::Protocol::V5 => "Deleted 3 retained messages.",
    });
    assert_eq!(nav.read_with(cx, |v, _| v.last_delete_report.clone()), want);
    assert_eq!(sent_count(cx, &nav), sent);
    choose_clear_local(cx);
    confirm_question(cx);
    wait(cx, "Clear local", |cx| {
        nav.read_with(cx, |v, _| v.store.list_len() == 0)
    });
    assert_eq!(
        kept_after_reconnect(cx, &nav, &sibling),
        [kept(&sibling, "v")]
    );
    // The filter hides the live copy of an empty message.
    click(cx, "retained-only");
    clear_kept(cx, &nav, &[&sibling]);
}

/// The status bar shows the progress of a delete. Cancel stops the sends: the broker keeps the
/// rest. The broker on 18860 allows one delete in flight, so the delete is still running.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn cancel_in_the_status_bar_stops_the_delete(cx: &mut TestAppContext) {
    let leaves: Vec<String> = (0..4).map(|i| i.to_string()).collect();
    let (mut cx, nav, branch, sibling) = start_below(cx, 18860, &leaves);
    let cx = &mut cx;
    let sent = sent_count(cx, &nav);
    choose_delete_below(cx);
    assert!(cx.debug_bounds("delete-below-4").is_some(), "no question");
    confirm_question(cx);
    draw_twice(cx);
    assert!(
        cx.debug_bounds("retained-progress").is_some(),
        "no progress"
    );
    click(cx, "retained-cancel");
    wait(cx, "the end of the delete", |cx| {
        nav.read_with(cx, |v, _| v.clear_batch.is_none())
    });
    draw_twice(cx);
    assert!(cx.debug_bounds("retained-progress").is_none());
    // MQTT 5 on this port.
    let report = nav.read_with(cx, |v, _| v.last_delete_report.clone());
    assert!(
        report.starts_with("Deleted ") && report.ends_with(" of 4 retained messages. Cancelled."),
        "{report}"
    );
    assert_eq!(sent_count(cx, &nav), sent);
    let left = nav.read_with(cx, |v, _| {
        let id = v.store.find(&branch).expect("node");
        v.store.retained_below(id, std::time::SystemTime::now())
    });
    assert!(!left.is_empty() && left.len() < 4, "left {}", left.len());
    let mut want: Vec<_> = left.iter().map(|t| kept(t, "v")).collect();
    want.push(kept(&sibling, "v"));
    want.sort();
    // The result covers the Connect button until it hides.
    for _ in 0..8 {
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        draw_twice(cx);
    }
    assert_eq!(kept_after_reconnect(cx, &nav, &sibling), want);
    let mut topics: Vec<&str> = left.iter().map(String::as_str).collect();
    topics.push(&sibling);
    clear_kept(cx, &nav, &topics);
}

/// The composer says that an empty payload with Retain clears the retained message. The hint
/// follows the payload, the mode and the switch, and the result of the clear shows beside it.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn the_composer_says_that_an_empty_retained_message_clears(cx: &mut TestAppContext) {
    let (mut cx, nav, topic, control) = start_with_retained(cx);
    let cx = &mut cx;
    let hint = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        draw_twice(cx);
        cx.debug_bounds("clear-hint").is_some()
    };
    // Retain is on and the payload has text.
    assert!(!hint(cx), "a payload with text clears nothing");
    compose_in_open_composer(cx, &topic, "", false);
    assert!(hint(cx), "no hint for an empty payload with Retain");
    // The switch decides, too.
    click(cx, "retain");
    assert!(!hint(cx), "without Retain nothing is cleared");
    click(cx, "retain");
    assert!(hint(cx));
    // A typed character ends the hint at once. Spaces are bytes in Text, but not in Hex.
    compose_in_open_composer(cx, &topic, " ", false);
    assert!(!hint(cx), "a space is a payload in Text mode");
    click_at(cx, "payload-mode", 0.5);
    compose_in_open_composer(cx, &topic, " ", false);
    assert!(hint(cx), "Hex ignores spaces");
    // JSON: an empty payload is not valid JSON, but it is right for a clear. Only the hint shows.
    click_at(cx, "payload-mode", 5. / 6.);
    compose_in_open_composer(cx, &topic, "", false);
    assert!(hint(cx));
    assert!(cx.debug_bounds("json-warning").is_none(), "two warnings");
    click(cx, "retain");
    wait(cx, "the JSON warning without Retain", |cx| {
        !hint(cx) && cx.debug_bounds("json-warning").is_some()
    });
    click(cx, "retain");
    click_at(cx, "payload-mode", 1. / 6.);

    // The hint is true: Publish clears the topic at the broker. The hint does not block it.
    compose_in_open_composer(cx, &topic, "", false);
    assert!(hint(cx));
    click(cx, "send");
    wait_live(cx, &nav, &topic, "");
    wait(cx, "the result beside the hint", |cx| {
        hint(cx)
            && nav.read_with(cx, |v, _| {
                v.last_result
                    .as_ref()
                    .is_some_and(|(_, t)| t == "Acknowledged")
            })
    });
    assert_eq!(
        kept_after_reconnect(cx, &nav, &control),
        [kept(&control, "control")]
    );
    clear_kept(cx, &nav, &[&control]);
}

/// JSON mode: the editor underlines the place of the error. The message shows on hover, and the
/// mark goes with a mode change and with the fix. It needs no broker.
#[gpui_kit::test]
fn the_composer_underlines_the_json_error(cx: &mut TestAppContext) {
    use gpui_kit::component::input::RopeExt as _;
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    let payload = nav.read_with(cx, |v, c| v.comp.read(c).payload.clone());
    // The marked byte ranges of the payload editor.
    let marks = |cx: &mut VisualTestContext| {
        draw_twice(cx);
        payload.read_with(cx, |e, _| {
            let set = e.diagnostics().expect("a code editor");
            set.range(0..e.text().len() + 1)
                .map(|d| (d.range.start, d.range.end))
                .collect::<Vec<_>>()
        })
    };
    let popover =
        |cx: &mut VisualTestContext| payload.read_with(cx, |e, _| e.diagnostic_popover().is_some());

    cx.simulate_keystrokes("secondary-shift-n");
    click_at(cx, "payload-mode", 5. / 6.);
    // "é" is two bytes: the mark is on the "x", at byte 9.
    compose_in_open_composer(cx, "j/t", "{\"é\": 1x}", true);
    wait(cx, "the mark", |cx| marks(cx) == [(8, 9)]);
    assert!(cx.debug_bounds("json-warning").is_some());

    click_at(cx, "payload-mode", 1. / 6.);
    wait(cx, "no mark in Text mode", |cx| marks(cx).is_empty());
    click_at(cx, "payload-mode", 5. / 6.);
    wait(cx, "the mark again", |cx| marks(cx) == [(8, 9)]);

    // The pointer on the underline opens the message.
    let at = payload
        .read_with(cx, |e, _| e.range_to_bounds(&(8..9)))
        .expect("the mark is in view")
        .center();
    cx.simulate_mouse_move(at, None, Modifiers::none());
    wait(cx, "the message", popover);
    assert!(
        payload.read_with(cx, |e, _| e.text().offset_to_position(8).character == 7),
        "the column counts characters"
    );

    // The fix takes the mark and the open message away.
    compose_in_open_composer(cx, "j/t", "{\"é\": 1}", false);
    wait(cx, "no mark", |cx| marks(cx).is_empty() && !popover(cx));
    assert!(cx.debug_bounds("json-warning").is_none());
}

/// The result of a JSON check for an old text or an old mode sets no mark. It needs no broker.
#[gpui_kit::test]
fn a_stale_json_check_sets_no_diagnostic(cx: &mut TestAppContext) {
    use crate::composer::PayloadMode;
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    let comp = nav.read_with(cx, |v, _| v.comp.clone());
    let payload = comp.read_with(cx, |c, _| c.payload.clone());
    // Starts a check of bad JSON and changes the state before the result, with no new check.
    let check = |cx: &mut VisualTestContext, then: Option<PayloadMode>, text: &'static str| {
        cx.update(|window, cx| {
            comp.update(cx, |c, cx| {
                c.mode = PayloadMode::Json;
                // `set_value` sends no Change event.
                let set = |text, window: &mut _, cx: &mut _| {
                    payload.update(cx, |e, cx| e.set_value(text, window, cx));
                };
                set("{x", window, cx);
                c.check_json(cx);
                set(text, window, cx);
                if let Some(mode) = then {
                    c.mode = mode;
                }
            });
        });
        cx.run_until_parked();
        payload.read_with(cx, |e, _| {
            let set = e.diagnostics().expect("a code editor");
            set.range(0..e.text().len() + 1).count()
        })
    };
    assert_eq!(check(cx, None, "{x"), 1, "a current result marks");
    // Drop the mark of the control.
    cx.update(|_, cx| comp.update(cx, |c, cx| c.mark_json_error(None, cx)));
    assert_eq!(check(cx, None, "{}"), 0, "old text");
    assert_eq!(check(cx, Some(PayloadMode::Text), "{x"), 0, "old mode");
}

/// The Tree marks a topic with a retained message with "R". The **Retained** toggle of the header shows
/// only such topics (Tree) and only retained messages (Messages). A clear at the broker removes
/// the mark and the row. The palette turns the filter off again.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn the_retained_mark_and_the_retained_only_filter_follow_the_broker(cx: &mut TestAppContext) {
    let (mut cx, nav, topic, control) = start_with_retained(cx);
    let cx = &mut cx;
    let root = topic.trim_end_matches("/a").to_owned();
    let plain = format!("{root}/plain");
    click(cx, "retain");
    send_composed(cx, &plain, "live", false);
    wait_live(cx, &nav, &plain, "live");
    click(cx, "retain");

    // Open the branch in the Tree: only the two retained topics have the mark.
    click_at(cx, "view-switch", 0.75);
    draw_twice(cx);
    for t in ["rl", &root] {
        let key = key_of(cx, &nav, t);
        double_click_dynamic(cx, format!("tree-{key}"));
        draw_twice(cx);
    }
    let mark = |cx: &mut VisualTestContext, t: &str| {
        let key = key_of(cx, &nav, t);
        draw_twice(cx);
        cx.debug_bounds(format!("tree-retained-{key}").leak())
            .is_some()
    };
    assert!(mark(cx, &topic) && mark(cx, &control));
    assert!(!mark(cx, &plain) && !mark(cx, &root));

    // The filter: the plain topic goes, and the parents stay.
    let shown = |cx: &mut VisualTestContext| {
        draw_twice(cx);
        let mut t = tree_topics(cx, &nav);
        t.sort();
        t
    };
    let parents = ["rl".to_owned(), root.clone()];
    let with = |leaves: &[&String]| -> Vec<String> {
        let leaves = leaves.iter().map(|t| (*t).clone());
        parents.iter().cloned().chain(leaves).collect()
    };
    click(cx, "retained-only");
    wait(cx, "the retained topics", |cx| {
        shown(cx) == with(&[&topic, &control])
    });

    // The Messages view has the same filter: the live message does not show.
    click_at(cx, "view-switch", 0.25);
    wait(cx, "the retained messages", |cx| {
        let rows = received_flags(cx, &nav);
        rows.len() == 2 && rows.iter().all(|r| r.3)
    });
    click_at(cx, "view-switch", 0.75);
    draw_twice(cx);

    // A clear at the broker takes the row away. The live echo has no retain flag: the app knows
    // it from the acknowledgement.
    send_composed(cx, &topic, "", false);
    wait(cx, "the end of the row", |cx| {
        shown(cx) == with(&[&control])
    });

    // The palette turns the filter off. The cleared topic has no mark now.
    cx.simulate_keystrokes("secondary-k");
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_input("Show all, not only retained");
    cx.simulate_keystrokes("enter");
    wait(cx, "all topics", |cx| {
        shown(cx) == with(&[&topic, &plain, &control])
    });
    assert!(!mark(cx, &topic) && mark(cx, &control));
    clear_kept(cx, &nav, &[&control]);
}

/// A retained message with a Message Expiry Interval: the mark goes at its end, with no message.
#[gpui_kit::test]
fn the_retained_mark_goes_when_the_message_expires(cx: &mut TestAppContext) {
    use navigator_core::net::Protocol;
    use navigator_core::{Incoming, MsgProps, Qos};
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    click_at(cx, "view-switch", 0.75);
    nav.update(cx, |v, cx| {
        v.store.insert(Incoming {
            generation: v.gate.generation(),
            topic: "exp".into(),
            payload: "kept".into(),
            qos: Qos::AtMostOnce,
            retain: true,
            props: MsgProps {
                message_expiry: Some(1),
                ..MsgProps::default()
            },
            received_at: std::time::SystemTime::now(),
            protocol: Protocol::V5,
            seq: 0,
            fresh_tick: 0,
        });
        cx.notify();
    });
    draw_twice(cx);
    let mark: &'static str = format!("tree-retained-{}", key_of(cx, &nav, "exp")).leak();
    assert!(cx.debug_bounds(mark).is_some(), "no mark");
    // Real time passes, because the expiry uses the clock of the system.
    std::thread::sleep(Duration::from_millis(1100));
    pass_time(cx, Duration::from_millis(1500));
    cx.update(|w, cx| w.draw(cx).clear(cx));
    assert!(cx.debug_bounds(mark).is_none(), "the mark stays");
    assert!(nav.read_with(cx, |v, _| v.expiry.is_none()), "a timer runs");
}

/// The Received rows: topic and payload.
fn received(cx: &mut VisualTestContext, nav: &Entity<Navigator>) -> Vec<(String, String)> {
    nav.read_with(cx, |v, _| {
        rows(v)
            .into_iter()
            .filter(|r| r.0 == Direction::Received)
            .map(|r| (r.1, r.2))
            .collect()
    })
}

/// The debug selector of the `⋯` button of a subscription row.
#[cfg(feature = "broker-tests")]
fn sub_row_menu(filter: &str) -> &'static str {
    Box::leak(format!("sub-menu-{filter}").into_boxed_str())
}

/// The debug selector of a subscription row (the test needs a `&'static str`).
fn sub_row(filter: &str) -> &'static str {
    Box::leak(format!("sub-{filter}").into_boxed_str())
}

#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn wildcard_subscriptions_match_by_level_and_show_only_follows_the_row(cx: &mut TestAppContext) {
    let (mut cx, nav) = start(cx);
    let cx = &mut cx;
    let p = format!("w{}", rid());
    let (plus, hash) = (format!("{p}/+/temp"), format!("{p}/#"));
    subscribe(cx, &nav, &plus);
    subscribe(cx, &nav, &hash);

    // `+` is one level: `a/temp` has two levels between P and temp, so only `#` takes it.
    let sent: Vec<(String, String)> = ["room1/temp", "room1/hum", "room1/a/temp"]
        .into_iter()
        .map(|t| (format!("{p}/{t}"), format!("v{}", rid())))
        .collect();
    for (i, (topic, text)) in sent.iter().enumerate() {
        publish(cx, topic, text, i == 0);
    }
    // Mosquitto sends one copy for each matching subscription (the filters overlap on
    // `room1/temp`), and the app shows each copy: 2 + 1 + 1 Received rows.
    wait(cx, "4 Received rows", |cx| received(cx, &nav).len() >= 4);
    let count =
        |got: &[(String, String)], m: &(String, String)| got.iter().filter(|r| *r == m).count();
    let got = received(cx, &nav);
    assert_eq!(got.len(), 4, "{got:?}");
    assert_eq!(
        [
            count(&got, &sent[0]),
            count(&got, &sent[1]),
            count(&got, &sent[2])
        ],
        [2, 1, 1],
        "{got:?}"
    );

    // The tree is the first view. It shows the first level only: a click selects, and a double
    // click opens one level.
    let shown = |cx: &mut VisualTestContext| -> Vec<String> {
        nav.update(cx, |v, _| {
            let ids = v.store.rows().to_vec();
            ids.into_iter()
                .filter_map(|id| v.store.get(id))
                .map(|n| n.topic.to_owned())
                .filter(|t| t.starts_with(&p))
                .collect()
        })
    };
    assert!(nav.read_with(cx, |v, _| v.view == View::Tree));
    wait(cx, "the tree row", |cx| {
        shown(cx) == std::slice::from_ref(&p)
    });
    let row = nav.update(cx, |v, _| {
        let ids = v.store.rows().to_vec();
        let id = ids
            .into_iter()
            .find(|id| v.store.get(*id).is_some_and(|n| n.topic == p))
            .expect("tree row");
        &*Box::leak(format!("tree-{}", super::node_key(id)).into_boxed_str())
    });
    click(cx, row);
    cx.run_until_parked();
    assert_eq!(
        shown(cx),
        std::slice::from_ref(&p),
        "a single click opened the node"
    );
    double_click(cx, row);
    wait(cx, "the second level", |cx| {
        shown(cx) == [p.clone(), format!("{p}/room1")]
    });

    // The row of `room1/temp` has the colour of the first matching subscription: `+/temp`, row 0.
    let colours: Vec<Option<usize>> = nav.update(cx, |v, _| {
        sent.iter()
            .map(|(t, _)| v.store.colour_of_topic(t))
            .collect()
    });
    assert_eq!(colours, [Some(0), Some(1), Some(1)]);

    // Click the row of a subscription: Show only. Then the rows follow the filter.
    click(cx, sub_row(&plus));
    wait(cx, "Show only +/temp", |cx| received(cx, &nav).len() == 2);
    let got = received(cx, &nav);
    assert!(got.iter().all(|r| *r == sent[0]), "{got:?}");
    click(cx, sub_row(&hash));
    wait(cx, "Show only #", |cx| received(cx, &nav).len() == 4);
}

/// A click on a topic with subtopics opens the details pane of a wide window. The tree rows keep
/// their place, so a double click on the same row still expands and collapses it. The count
/// column is at the right of the row: its double click works too.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn a_click_on_a_parent_topic_opens_the_pane_and_a_double_click_still_toggles_it(
    cx: &mut TestAppContext,
) {
    let (mut cx, nav) = start(cx);
    let cx = &mut cx;
    let u = format!("pt{}", rid());
    let (b, leaf) = (format!("{u}/b"), format!("{u}/b/c"));
    subscribe(cx, &nav, &format!("{u}/#"));
    publish(cx, &leaf, "x", true);
    wait(cx, "the leaf", |cx| {
        nav.read_with(cx, |v, _| v.store.find(&leaf).is_some())
    });
    click_at(cx, "view-switch", 0.75);
    draw_twice(cx);
    assert!(nav.read_with(cx, |v, _| !v.narrow && !v.details_open));
    // A double click on the first level expands it.
    let row = |cx: &mut VisualTestContext, t: &str| -> &'static str {
        let id = nav.read_with(cx, |v, _| v.store.find(t).expect("topic"));
        format!("tree-{}", super::node_key(id)).leak()
    };
    let expanded = |cx: &mut VisualTestContext, t: &str| {
        nav.read_with(cx, |v, _| {
            v.store
                .get(v.store.find(t).expect("topic"))
                .expect("node")
                .expanded
        })
    };
    let shown_topic =
        |cx: &mut VisualTestContext| nav.read_with(cx, |v, _| v.selected_topic().map(|t| t.0));
    let r = row(cx, &u);
    double_click(cx, r);
    wait(cx, "the row of b", |cx| {
        draw_twice(cx);
        let r = row(cx, &b);
        cx.debug_bounds(r).is_some()
    });
    // One click on `b` opens the pane with its topic (the pane starts closed here).
    click(cx, "close-details");
    draw_twice(cx);
    assert!(nav.read_with(cx, |v, _| !v.details_open));
    let r = row(cx, &b);
    click(cx, r);
    draw_twice(cx);
    assert!(nav.read_with(cx, |v, _| v.details_open));
    assert!(cx.debug_bounds("details-pane").is_some());
    wait(cx, "the pane shows b", |cx| {
        shown_topic(cx).as_deref() == Some(b.as_str())
    });
    // A double click on `b` toggles it, and the pane stays.
    let before = expanded(cx, &b);
    double_click(cx, r);
    draw_twice(cx);
    assert_ne!(expanded(cx, &b), before);
    assert!(nav.read_with(cx, |v, _| v.details_open));
    // The count column with the pane closed: the first click opens the pane, and the second
    // press lands in the pane. The row does not get it. The parent may stay as it is, but no
    // other row toggles, and the selection and the pane stay right.
    click(cx, "close-details");
    draw_twice(cx);
    assert!(nav.read_with(cx, |v, _| !v.details_open));
    let (before_b, before_u) = (expanded(cx, &b), expanded(cx, &u));
    let bounds = cx.debug_bounds(r).expect("row");
    let at = gpui_kit::point(
        bounds.origin.x + bounds.size.width * 0.97,
        bounds.center().y,
    );
    let press = |cx: &mut VisualTestContext, at: gpui_kit::Point<gpui_kit::Pixels>, n: usize| {
        cx.simulate_event(gpui_kit::MouseDownEvent {
            button: gpui_kit::MouseButton::Left,
            position: at,
            click_count: n,
            ..Default::default()
        });
        cx.simulate_event(gpui_kit::MouseUpEvent {
            button: gpui_kit::MouseButton::Left,
            position: at,
            click_count: n,
            ..Default::default()
        });
    };
    press(cx, at, 1);
    cx.run_until_parked();
    draw_twice(cx);
    assert!(nav.read_with(cx, |v, _| v.details_open));
    assert!(
        cx.debug_bounds("details-pane").expect("pane").contains(&at),
        "the point is not in the pane"
    );
    press(cx, at, 2);
    cx.run_until_parked();
    draw_twice(cx);
    assert_eq!(expanded(cx, &u), before_u);
    assert_eq!(expanded(cx, &b), before_b);
    assert_eq!(shown_topic(cx).as_deref(), Some(b.as_str()));
    assert!(nav.read_with(cx, |v, _| v.details_open));

    // A second press on another row never toggles that row: it is a single click there.
    let (ru, rb) = (row(cx, &u), row(cx, &b));
    click(cx, rb);
    let before_u = expanded(cx, &u);
    let at_u = cx.debug_bounds(ru).expect("row u").center();
    press(cx, at_u, 2);
    cx.run_until_parked();
    draw_twice(cx);
    assert_eq!(expanded(cx, &u), before_u);
    assert_eq!(shown_topic(cx).as_deref(), Some(u.as_str()));

    // The chevron: one click toggles the parent and opens the pane.
    click(cx, "close-details");
    draw_twice(cx);
    let id = nav.read_with(cx, |v, _| v.store.find(&b).expect("topic"));
    let chevron: &'static str = format!("tree-chevron-{}", super::node_key(id)).leak();
    let before = expanded(cx, &b);
    click(cx, chevron);
    cx.run_until_parked();
    draw_twice(cx);
    assert_ne!(expanded(cx, &b), before);
    assert!(nav.read_with(cx, |v, _| v.details_open));
    assert_eq!(shown_topic(cx).as_deref(), Some(b.as_str()));

    // The menu of the pane opens: its last item, Expand, widens the pane.
    let narrow = pane_widths(cx).0;
    click(cx, "details-more");
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_keystrokes("end enter");
    cx.run_until_parked();
    draw_twice(cx);
    let wide = pane_widths(cx).0;
    assert!(
        wide > narrow + 100.,
        "the pane did not widen: {narrow} {wide}"
    );
}

/// Opens the tree with `<u>/b/c` and `<u>` expanded, with the real broker. Returns the names.
#[cfg(feature = "broker-tests")]
fn parent_tree(
    cx: &mut VisualTestContext,
    nav: &Entity<Navigator>,
    prefix: &str,
) -> (String, String) {
    let u = format!("{prefix}{}", rid());
    let b = format!("{u}/b");
    subscribe(cx, nav, &format!("{u}/#"));
    publish(cx, &format!("{b}/c"), "x", true);
    wait(cx, "the leaf", |cx| {
        nav.read_with(cx, |v, _| v.store.find(&format!("{b}/c")).is_some())
    });
    click_at(cx, "view-switch", 0.75);
    draw_twice(cx);
    (u, b)
}

/// Presses and click sequences on a parent topic. One window, with the real broker.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn a_click_sequence_on_a_parent_topic_toggles_once_and_keeps_off_the_pane(cx: &mut TestAppContext) {
    let (mut cx, nav) = start(cx);
    let cx = &mut cx;
    let (u, _b) = parent_tree(cx, &nav, "pp");
    canceled_press_checks(cx, &nav, &u);
    close_details(cx, &nav);
    second_press_checks(cx, &nav, &u);
    close_details(cx, &nav);
    chevron_checks(cx, &nav, &u);
}

#[cfg(feature = "broker-tests")]
fn close_details(cx: &mut VisualTestContext, nav: &Entity<Navigator>) {
    if nav.read_with(cx, |v, _| v.details_open) {
        click(cx, "close-details");
        draw_twice(cx);
    }
}

/// A far-right double click on a closed-pane row: the second press can land on a control of the
/// new pane (the History tab). The pane takes no press that continues the sequence.
#[cfg(feature = "broker-tests")]
fn second_press_checks(cx: &mut VisualTestContext, nav: &Entity<Navigator>, u: &str) {
    use super::details::DetailTab;
    let ru: &'static str = format!("tree-{}", key_of(cx, nav, u)).leak();
    // The row of `u` is the top row. Find the History tab in the open pane.
    click(cx, ru);
    draw_twice(cx);
    let tab = cx.debug_bounds("tab-history").expect("tab").center();
    click(cx, "close-details");
    draw_twice(cx);
    let row = cx.debug_bounds(ru).expect("row u");
    assert!(
        row.contains(&tab),
        "the point is not on the closed-pane row"
    );
    let tab_now = |cx: &mut VisualTestContext| nav.read_with(cx, |v, c| v.pane.read(c).insp.tab);
    let settle = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        draw_twice(cx);
    };
    // Sequence A: press 1 opens the pane, press 2 is taken, press 3 (a retry) is delivered.
    press_at(cx, tab, 1);
    settle(cx);
    assert!(nav.read_with(cx, |v, _| v.details_open));
    assert!(
        cx.debug_bounds("tab-history").expect("tab").contains(&tab),
        "the History tab is not under the point"
    );
    press_at(cx, tab, 2);
    settle(cx);
    assert!(tab_now(cx) == DetailTab::Value, "press 2 changed the tab");
    press_at(cx, tab, 3);
    settle(cx);
    assert!(tab_now(cx) == DetailTab::History, "press 3 was lost");
    // Sequence B: a canceled first press (released outside), then a click with a count of 2 opens
    // the pane. The next press (count 3) is taken. It does not toggle or select anything else.
    click(cx, "tab-message");
    click(cx, "close-details");
    settle(cx);
    let away = cx.debug_bounds("view-switch").expect("switch").center();
    cx.simulate_event(gpui_kit::MouseDownEvent {
        button: gpui_kit::MouseButton::Left,
        position: tab,
        click_count: 1,
        ..Default::default()
    });
    cx.simulate_event(gpui_kit::MouseUpEvent {
        button: gpui_kit::MouseButton::Left,
        position: away,
        click_count: 1,
        ..Default::default()
    });
    press_at(cx, tab, 2);
    settle(cx);
    assert!(nav.read_with(cx, |v, _| v.details_open));
    assert!(tab_now(cx) == DetailTab::Value);
    press_at(cx, tab, 3);
    settle(cx);
    assert!(tab_now(cx) == DetailTab::Value, "press 3 changed the tab");
    // A fresh double click in the topic field of the pane still selects a word.
    let field = cx.debug_bounds("details-topic").expect("topic field");
    let at = gpui_kit::point(field.origin.x + px(8.), field.center().y);
    press_at(cx, at, 1);
    press_at(cx, at, 2);
    cx.simulate_keystrokes("secondary-c");
    let copied = cx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .unwrap_or_default();
    // The topic starts with `u`, one alphanumeric word.
    assert_eq!(copied, u);
}

/// A press that is canceled (released outside the row) does not arm a later double click: the
/// next click with a count of 2 does not toggle the parent.
#[cfg(feature = "broker-tests")]
fn canceled_press_checks(cx: &mut VisualTestContext, nav: &Entity<Navigator>, u: &str) {
    let ru: &'static str = format!("tree-{}", key_of(cx, nav, u)).leak();
    let body = cx.debug_bounds(ru).expect("row").center();
    let before = is_expanded(cx, nav, u);
    click(cx, ru);
    let away = cx.debug_bounds("view-switch").expect("switch").center();
    cx.simulate_event(gpui_kit::MouseDownEvent {
        button: gpui_kit::MouseButton::Left,
        position: body,
        click_count: 1,
        ..Default::default()
    });
    cx.simulate_event(gpui_kit::MouseUpEvent {
        button: gpui_kit::MouseButton::Left,
        position: away,
        click_count: 1,
        ..Default::default()
    });
    press_at(cx, body, 2);
    cx.run_until_parked();
    draw_twice(cx);
    assert_eq!(is_expanded(cx, nav, u), before);
    // A real double click still toggles once.
    double_click(cx, ru);
    draw_twice(cx);
    assert_ne!(is_expanded(cx, nav, u), before);
}

/// The chevron: no Tab stop, the keys work from the list, one toggle for each sequence.
#[cfg(feature = "broker-tests")]
fn chevron_checks(cx: &mut VisualTestContext, nav: &Entity<Navigator>, u: &str) {
    let ru: &'static str = format!("tree-{}", key_of(cx, nav, u)).leak();
    let chev: &'static str = format!("tree-chevron-{}", key_of(cx, nav, u)).leak();
    // One press on the chevron toggles. Its second press (click count 2) does nothing.
    let at = cx.debug_bounds(chev).expect("chevron").center();
    let before = is_expanded(cx, nav, u);
    press_at(cx, at, 1);
    press_at(cx, at, 2);
    cx.run_until_parked();
    draw_twice(cx);
    assert_ne!(is_expanded(cx, nav, u), before);
    // A pair that is on the chevron and then on the row body: no second toggle.
    let before = is_expanded(cx, nav, u);
    let at = cx.debug_bounds(chev).expect("chevron").center();
    press_at(cx, at, 1);
    let body = cx.debug_bounds(ru).expect("row").center();
    press_at(cx, body, 2);
    cx.run_until_parked();
    draw_twice(cx);
    assert_ne!(is_expanded(cx, nav, u), before);
    // The same on the row body and then on the chevron.
    let before = is_expanded(cx, nav, u);
    let body = cx.debug_bounds(ru).expect("row").center();
    press_at(cx, body, 1);
    let at = cx.debug_bounds(chev).expect("chevron").center();
    press_at(cx, at, 2);
    cx.run_until_parked();
    draw_twice(cx);
    assert_eq!(is_expanded(cx, nav, u), before);
    // The list focus: Right and Left expand and collapse. Tab leaves the tree.
    click(cx, ru);
    draw_twice(cx);
    let list_has_focus = |cx: &mut VisualTestContext| {
        cx.update(|w, cx| nav.read(cx).list_focus.contains_focused(w, cx))
    };
    assert!(list_has_focus(cx));
    cx.simulate_keystrokes("right");
    draw_twice(cx);
    assert!(is_expanded(cx, nav, u));
    cx.simulate_keystrokes("left");
    draw_twice(cx);
    assert!(!is_expanded(cx, nav, u));
    // Enter opens the pane again after the close button.
    click(cx, "close-details");
    draw_twice(cx);
    assert!(nav.read_with(cx, |v, _| !v.details_open));
    click(cx, ru);
    click(cx, "close-details");
    draw_twice(cx);
    cx.simulate_keystrokes("enter");
    draw_twice(cx);
    assert!(nav.read_with(cx, |v, _| v.details_open));
    cx.simulate_keystrokes("tab");
    draw_twice(cx);
    assert!(!list_has_focus(cx), "Tab stayed in the tree");
}

fn key_of(cx: &mut VisualTestContext, nav: &Entity<Navigator>, t: &str) -> String {
    let id = nav.read_with(cx, |v, _| v.store.find(t).expect("topic"));
    super::node_key(id).to_string()
}

fn is_expanded(cx: &mut VisualTestContext, nav: &Entity<Navigator>, t: &str) -> bool {
    nav.read_with(cx, |v, _| {
        v.store
            .get(v.store.find(t).expect("topic"))
            .expect("node")
            .expanded
    })
}

fn press_at(cx: &mut VisualTestContext, at: gpui_kit::Point<gpui_kit::Pixels>, n: usize) {
    cx.simulate_event(gpui_kit::MouseDownEvent {
        button: gpui_kit::MouseButton::Left,
        position: at,
        click_count: n,
        ..Default::default()
    });
    cx.simulate_event(gpui_kit::MouseUpEvent {
        button: gpui_kit::MouseButton::Left,
        position: at,
        click_count: n,
        ..Default::default()
    });
}

/// With the paused count shown and a centre of 360 px (1100 px window, 380 px and 360 px side
/// panes), the Tree header keeps its controls inside it, and the details pane that opens does not
/// move the rows. It needs no broker.
#[gpui_kit::test]
fn the_paused_tree_header_fits_a_360_px_centre_and_the_rows_stay_when_the_pane_opens(
    cx: &mut TestAppContext,
) {
    let (mut cx, nav) = open_empty_with(cx, vec![380., 360.]);
    let cx = &mut cx;
    cx.simulate_resize(size(px(1100.), px(900.)));
    click_at(cx, "view-switch", 0.75);
    draw_twice(cx);
    assert_eq!(nav.read_with(cx, |v, _| v.view), View::Tree);
    insert_msg(cx, &nav, "ph/a", "1");
    draw_twice(cx);
    // The pane closes with its button.
    if nav.read_with(cx, |v, _| v.details_open) {
        click(cx, "close-details");
        draw_twice(cx);
    }
    assert!(nav.read_with(cx, |v, _| !v.details_open));
    click(cx, "pause");
    insert_msg(cx, &nav, "ph/b", "2");
    draw_twice(cx);
    assert!(nav.read_with(cx, |v, _| v.store.is_paused() && v.store.paused_new() > 0));
    let centre = cx.debug_bounds("centre-pane").expect("centre");
    let fits = |cx: &mut VisualTestContext| {
        let c = cx.debug_bounds("centre-pane").expect("centre");
        for s in [
            "view-switch",
            "filter",
            "retained-only",
            "sort-topics",
            "pause",
            "message-actions",
        ] {
            let b = cx.debug_bounds(s).expect(s);
            assert!(
                b.origin.x >= c.origin.x && b.right() <= c.right() + px(0.5),
                "{s} is outside the header: {b:?} {c:?}"
            );
        }
    };
    fits(cx);
    let row_y = |cx: &mut VisualTestContext| {
        let id = nav.read_with(cx, |v, _| v.store.find("ph").expect("topic"));
        cx.debug_bounds(format!("tree-{}", super::node_key(id)).leak())
            .expect("row")
            .origin
            .y
    };
    let before = row_y(cx);
    // A click on the row opens the pane (a wide window).
    let id = nav.read_with(cx, |v, _| v.store.find("ph").expect("topic"));
    click(cx, format!("tree-{}", super::node_key(id)).leak());
    draw_twice(cx);
    assert!(nav.read_with(cx, |v, _| v.details_open));
    let want = cx.update(|w, _| f32::from(super::ui(360.).to_pixels(w.rem_size())));
    near(pane_widths(cx).1, want, "the centre width");
    assert!(
        cx.debug_bounds("centre-pane").expect("centre").size.width < centre.size.width + px(1.)
    );
    fits(cx);
    assert_eq!(row_y(cx), before);
    // The check mark of the filter needs more room.
    assert!(cx.debug_bounds("retained-only-check").is_none());
    click(cx, "retained-only");
    draw_twice(cx);
    assert!(cx.debug_bounds("retained-only-check").is_some());
    fits(cx);
    // The hint of the composer wraps in the narrow centre: no text is cut off.
    cx.simulate_keystrokes("secondary-shift-n");
    draw_twice(cx);
    click(cx, "retain");
    draw_twice(cx);
    let (c, t) = (
        cx.debug_bounds("centre-pane").expect("centre"),
        cx.debug_bounds("clear-hint-text").expect("hint"),
    );
    assert!(t.right() <= c.right(), "the hint is cut off: {t:?} {c:?}");
    assert!(t.size.height > px(20.), "the hint has one line: {t:?}");
}

/// On Windows the title bar is the caption of the window. A press that no element stops goes to
/// the system move loop, and the loop takes the release: the click never comes. So each control
/// of the bar must stop the press, and the free bar must not (it moves the window).
#[gpui_kit::test]
fn title_bar_controls_take_the_press_and_the_free_bar_does_not(cx: &mut TestAppContext) {
    use gpui_kit::{
        MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, point,
    };
    let (mut cx, _nav) = open(cx);
    let cx = &mut cx;
    let press = |cx: &mut VisualTestContext, at| {
        cx.update(|w, cx| {
            w.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: at,
                    ..Default::default()
                }),
                cx,
            );
            let r = w.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: at,
                    click_count: 1,
                    ..Default::default()
                }),
                cx,
            );
            w.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: at,
                    click_count: 1,
                    ..Default::default()
                }),
                cx,
            );
            r.propagate
        })
    };
    for id in ["connection-menu", "settings", "connect"] {
        let at = cx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("no {id}"))
            .center();
        assert!(!press(cx, at), "{id}: the press goes on to the window move");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }
    assert!(
        press(cx, point(px(700.), px(16.))),
        "the free bar must move the window"
    );
}

/// Tab from the topic filter input of the left pane reaches the list, also before a row is
/// selected.
#[gpui_kit::test]
fn tab_reaches_the_message_list(cx: &mut TestAppContext) {
    let (mut cx, nav) = open(cx);
    let input: Entity<InputState> = nav.read_with(&cx, |v, _| v.sub_input.clone());
    cx.update(|w, cx| input.update(cx, |i, cx| i.focus(w, cx)));
    let focused = |cx: &mut VisualTestContext| {
        let list = nav.read_with(cx, |v, _| v.list_focus.clone());
        cx.update(|w, _| list.is_focused(w))
    };
    assert!(!focused(&mut cx));
    // Some controls (the QoS list and the buttons of the header) come before the list in the Tab
    // order, so the test presses Tab until the list has the focus. No row is selected.
    for _ in 0..8 {
        if focused(&mut cx) {
            break;
        }
        cx.simulate_keystrokes("tab");
    }
    assert!(focused(&mut cx), "Tab did not reach the list");
}

/// "Switch connection" while connected: the menu button has the focus after the question, not
/// the primary button. The dialog gives the focus back only when nothing has it.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn switch_connection_leaves_the_focus_on_the_menu_button(cx: &mut TestAppContext) {
    let (mut cx, nav) = start(cx);
    let cx = &mut cx;
    let other = Profile {
        name: "other".into(),
        host: "localhost".into(),
        port: 18830,
        transport: Transport::Tcp,
        client_id: format!("nav-gui-{}", Uuid::new_v4()),
        subscriptions: Vec::new(),
        ..Profile::default()
    };
    let id = other.id;
    nav.update(cx, |v, _| v.settings.profiles.push(other));
    cx.update(|w, cx| nav.update(cx, |v, cx| v.request_switch(id, false, w, cx)));
    cx.run_until_parked();
    draw_twice(cx);
    assert!(cx.update(|w, cx| w.has_active_dialog(cx)), "no question");
    confirm_question(cx);
    for _ in 0..6 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        cx.update(|w, cx| w.draw(cx).clear(cx));
    }
    let menu = nav.read_with(cx, |v, _| v.menu_focus.clone());
    assert!(
        cx.update(|w, _| menu.is_focused(w)),
        "the menu button has no focus after Switch connection"
    );
}

/// Settings → About opens the dialog with the version. Tab reaches a link and Enter opens it.
/// Copy diagnostics puts the text on the clipboard, and Escape closes the dialog.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn about_opens_from_the_settings_menu_shows_the_version_and_closes_with_escape(
    cx: &mut TestAppContext,
) {
    let (mut cx, _nav) = start(cx);
    let cx = &mut cx;
    click(cx, "settings");
    cx.run_until_parked();
    // About is the last item of the menu.
    cx.simulate_keystrokes("up enter");
    cx.run_until_parked();
    draw_twice(cx);
    assert!(
        cx.update(|w, cx| w.has_active_dialog(cx)),
        "no About dialog"
    );
    assert!(
        cx.debug_bounds("about-version").is_some(),
        "the About dialog shows no version"
    );
    // The focus starts on Close, so Enter on open opens no link.
    assert_eq!(cx.opened_url(), None);
    // Tab leaves Close, goes once through the dialog and then reaches the first link. Enter
    // opens it.
    for _ in 0..2 {
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        draw_twice(cx);
    }
    press(cx, "enter");
    assert_eq!(
        cx.opened_url().as_deref(),
        Some(env!("CARGO_PKG_REPOSITORY"))
    );
    click(cx, "about-copy");
    cx.run_until_parked();
    let copied = cx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .unwrap_or_default();
    assert!(
        copied.contains(concat!("MQTT Navigator ", env!("CARGO_PKG_VERSION")))
            && copied.contains("Connection: Connected"),
        "{copied}"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        !cx.update(|w, cx| w.has_active_dialog(cx)),
        "Escape did not close About"
    );
}

/// A switch back to a profile with as many rows as the other one must draw its own rows, also
/// when the focus does not move. It needs no broker.
#[gpui_kit::test]
fn the_sub_list_follows_a_profile_switch_without_a_focus_change(cx: &mut TestAppContext) {
    use navigator_core::model::Qos;
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    let with = |name: &str, filter: &str| Profile {
        name: name.into(),
        subscriptions: vec![(filter.into(), Qos::AtMostOnce)],
        ..Profile::default()
    };
    let (a, b) = (with("A", "a/one"), with("B", "b/one"));
    let (ia, ib) = (a.id, b.id);
    cx.update(|_, cx| {
        nav.update(cx, |v, _| {
            v.settings.profiles = vec![a, b];
            v.set_active(v.settings.profiles.first().cloned());
        })
    });
    let drawn = |cx: &mut VisualTestContext, f: &str| {
        for _ in 0..3 {
            cx.update(|_, cx| nav.update(cx, |_, cx| cx.notify()));
            cx.run_until_parked();
        }
        cx.debug_bounds(sub_row(f)).is_some()
    };
    assert!(drawn(cx, "a/one"));
    for (to, shown, gone) in [
        (ib, "b/one", "a/one"),
        (ia, "a/one", "b/one"),
        (ib, "b/one", "a/one"),
    ] {
        cx.update(|w, cx| nav.update(cx, |v, cx| v.request_switch(to, false, w, cx)));
        assert!(
            drawn(cx, shown) && !drawn(cx, gone),
            "the list shows {gone} after the switch"
        );
    }
}

/// A topic that sends all the time must not show "Formatting…": a new message of the shown topic
/// keeps the finished text until the new text is ready. It needs no broker.
#[gpui_kit::test]
fn a_busy_topic_keeps_its_finished_text_while_the_next_one_formats(cx: &mut TestAppContext) {
    use super::details::PayloadView;
    use navigator_core::net::Protocol;
    use navigator_core::store::Insert;
    use navigator_core::{Incoming, MsgProps, Qos};
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    let send = |cx: &mut VisualTestContext, text: &'static str| {
        nav.update(cx, |v, cx| {
            let r = v.store.insert(Incoming {
                generation: 0,
                topic: "busy".into(),
                payload: text.into(),
                qos: Qos::AtMostOnce,
                retain: false,
                props: MsgProps::default(),
                received_at: std::time::SystemTime::UNIX_EPOCH,
                protocol: Protocol::V5,
                seq: 0,
                fresh_tick: 0,
            });
            let Insert::Stored(id) = r else {
                panic!("not stored");
            };
            v.select(id, v.gate.generation(), v.store.epoch(), false, cx);
        });
    };
    // The first render too: a message that comes while the first job runs must not cancel it.
    send(cx, "aa");
    cx.update(|w, cx| {
        w.draw(cx).clear(cx);
    });
    let first = nav.read_with(cx, |v, cx| v.pane.read(cx).insp.want);
    send(cx, "zz");
    cx.update(|w, cx| {
        w.draw(cx).clear(cx);
    });
    assert!(
        nav.read_with(cx, |v, cx| v.pane.read(cx).insp.want == first),
        "a new message replaced the first job"
    );
    wait(cx, "the first text", |cx| {
        nav.read_with(cx, |v, cx| v.pane.read(cx).insp.full == "zz")
    });
    send(cx, "bb");
    // One draw starts the job. The job has not run yet.
    cx.update(|w, cx| {
        w.draw(cx).clear(cx);
    });
    assert!(
        nav.read_with(cx, |v, cx| matches!(
            v.pane.read(cx).insp.view,
            PayloadView::Done { .. }
        )),
        "the pane shows Formatting… for a new message of the same topic"
    );
    wait(cx, "the second text", |cx| {
        nav.read_with(cx, |v, cx| v.pane.read(cx).insp.full == "bb")
    });
    // A message that comes before the job ends must not cancel it: with a slow formatter the
    // text would never change. The job for "cc" ends first, then one for the newest message.
    send(cx, "cc");
    cx.update(|w, cx| {
        w.draw(cx).clear(cx);
    });
    let running = nav.read_with(cx, |v, cx| v.pane.read(cx).insp.want);
    send(cx, "dd");
    cx.update(|w, cx| {
        w.draw(cx).clear(cx);
    });
    assert!(
        nav.read_with(cx, |v, cx| v.pane.read(cx).insp.want == running),
        "a new message replaced the running job"
    );
    wait(cx, "the newest text", |cx| {
        nav.read_with(cx, |v, cx| v.pane.read(cx).insp.full == "dd")
    });
}

/// Stores a message of `len` bytes on the topic "big", selects it and draws once.
fn send_big(cx: &mut VisualTestContext, nav: &Entity<Navigator>, len: usize) {
    send_payload(cx, nav, vec![b'x'; len]);
}

/// Stores a message with this payload on the topic "big", selects it and draws once.
fn send_payload(cx: &mut VisualTestContext, nav: &Entity<Navigator>, payload: Vec<u8>) {
    use navigator_core::net::Protocol;
    use navigator_core::store::Insert;
    use navigator_core::{Incoming, MsgProps, Qos};
    nav.update(cx, |v, cx| {
        let r = v.store.insert(Incoming {
            generation: 0,
            topic: "big".into(),
            payload: payload.into(),
            qos: Qos::AtMostOnce,
            retain: false,
            props: MsgProps::default(),
            received_at: std::time::SystemTime::UNIX_EPOCH,
            protocol: Protocol::V5,
            seq: 0,
            fresh_tick: 0,
        });
        let Insert::Stored(id) = r else {
            panic!("not stored");
        };
        v.select(id, v.gate.generation(), v.store.epoch(), false, cx);
    });
    cx.update(|w, cx| {
        w.draw(cx).clear(cx);
    });
}

/// The key table, in one window: the shortcuts work with no focus, the main key is the one of the
/// platform, and the shortcut text comes from the key bindings. It needs no broker.
#[gpui_kit::test]
fn the_shortcuts_come_from_one_key_table(cx: &mut TestAppContext) {
    let (mut cx, nav) = open(cx);
    the_key_bindings_use_the_main_key_of_the_platform(&mut cx);
    shortcut_text_comes_from_the_key_bindings(&mut cx);
    app_shortcuts_work_when_nothing_has_the_focus(&mut cx, &nav);
}

/// The app shortcuts work before the user clicks anything, even if no control has the focus
/// (the window starts inactive on Windows). It needs no broker.
fn app_shortcuts_work_when_nothing_has_the_focus(
    cx: &mut VisualTestContext,
    nav: &Entity<Navigator>,
) {
    cx.update(|w, cx| w.blur(cx));
    cx.update(|w, cx| {
        w.draw(cx).clear(cx);
    });
    cx.simulate_keystrokes("secondary-shift-n");
    assert!(
        nav.read_with(cx, |v, c| v.comp.read(c).vis.open),
        "the composer is closed"
    );
}

/// A JSON payload over the first limit shows its start as plain text, not a blank pane. It needs
/// no broker.
#[gpui_kit::test]
fn a_json_payload_over_the_limit_shows_its_start(cx: &mut TestAppContext) {
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    let mut json = b"[".to_vec();
    while json.len() < 300 * 1024 {
        json.extend_from_slice(b"{\"a\":1},");
    }
    json.extend_from_slice(b"0]");
    send_payload(cx, &nav, json);
    wait(cx, "the first part of the text", |cx| {
        nav.read_with(cx, |v, cx| v.pane.read(cx).insp.full.len() == 256 * 1024)
    });
    assert!(nav.read_with(cx, |v, cx| {
        v.pane.read(cx).insp.full.starts_with("[{\"a\":1},")
    }));
    // The editor, not only the decoded text, has the start of the payload.
    wait(cx, "the text in the editor", |cx| {
        let editor = nav.read_with(cx, |v, cx| v.pane.read(cx).insp.editor.clone());
        cx.update(|_, cx| editor.read(cx).value().starts_with("[{\"a\":1},"))
    });
}

/// A finished render draws the pane: the Show more button needs no other event. While a new
/// message of the shown topic formats, and while messages come faster than the formatter ends,
/// Show more stays available and clickable, and its expansion still applies to the newest
/// message. It needs no broker.
#[gpui_kit::test]
fn show_more_comes_with_a_finished_render_and_applies_to_the_newest_message_of_a_busy_topic(
    cx: &mut TestAppContext,
) {
    use super::details::PayloadView;
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    send_big(cx, &nav, 200 * 1024);
    draw_twice(cx);
    assert!(cx.debug_bounds("show-more").is_none());
    wait(cx, "the render", |cx| {
        nav.read_with(cx, |v, cx| {
            let i = &v.pane.read(cx).insp;
            matches!(i.view, PayloadView::Done { .. }) && i.more_task.is_none()
        })
    });
    draw_twice(cx);
    assert!(
        cx.debug_bounds("show-more").is_some(),
        "the pane did not draw after the job"
    );
    // Each message arrives before the job of the one before it ends. The job for the new message
    // has started, but it has not run yet.
    send_big(cx, &nav, 300 * 1024);
    assert!(
        nav.read_with(cx, |v, cx| v.pane.read(cx).insp.running),
        "the job for the new message does not run"
    );
    assert!(
        cx.debug_bounds("show-more").is_some(),
        "Show more is not available while the new text formats"
    );
    send_big(cx, &nav, 220 * 1024);
    assert!(
        cx.debug_bounds("show-more").is_some(),
        "Show more is not clickable on a busy topic"
    );
    // The click handler is `show_more`. A real click mid-flood redraws the pane under the mouse.
    let pane = nav.read_with(cx, |v, _| v.pane.clone());
    cx.update(|w, cx| pane.update(cx, |p, cx| p.show_more(w, cx)));
    send_big(cx, &nav, 230 * 1024);
    wait(cx, "the newest text", |cx| {
        nav.read_with(cx, |v, cx| v.pane.read(cx).insp.full.len() == 230 * 1024)
    });
    wait(cx, "the expansion", |cx| {
        nav.read_with(cx, |v, cx| v.pane.read(cx).insp.shown_len >= 64 * 1024)
    });
}

/// With no connection, the publish key stores no error and records no message. Remove drops the
/// row at once (also one that is stuck in NotRemoved) and saves the list. It needs no broker.
#[gpui_kit::test]
fn offline_the_publish_key_stores_no_error_and_remove_drops_the_row(cx: &mut TestAppContext) {
    use navigator_core::model::Qos;
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    cx.simulate_keystrokes("secondary-shift-n");
    cx.simulate_input("off/line");
    cx.simulate_keystrokes("secondary-enter");
    cx.run_until_parked();
    nav.read_with(cx, |v, c| {
        let comp = v.comp.read(c);
        assert!(comp.vis.open, "the composer is closed");
        assert_eq!(comp.read_draft(c).topic, "off/line");
        assert!(comp.error.is_none());
        assert!(rows(v).is_empty());
    });
    cx.update(|_, cx| {
        nav.update(cx, |v, cx| {
            let id = v.profile.as_ref().expect("profile").id;
            v.settings.profiles[0].subscriptions = vec![
                ("a/one".into(), Qos::AtMostOnce),
                ("b/one".into(), Qos::AtMostOnce),
            ];
            v.set_active(v.settings.profiles.first().cloned());
            assert_eq!(v.profile.as_ref().map(|p| p.id), Some(id));
            v.subs.rows[1].state = SubState::NotRemoved("Queue full.".into());
            v.remove_sub("a/one", cx);
            v.remove_sub("b/one", cx);
        })
    });
    nav.read_with(cx, |v, _| {
        assert!(v.subs.rows.is_empty());
        assert!(v.settings.profiles[0].subscriptions.is_empty());
    });
}

/// The Show more button must stay inside the details pane. It needs no broker.
#[gpui_kit::test]
fn the_show_more_button_stays_inside_the_details_pane(cx: &mut TestAppContext) {
    use navigator_core::net::Protocol;
    use navigator_core::store::Insert;
    use navigator_core::{Incoming, MsgProps, Qos};
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    nav.update(cx, |v, cx| {
        let r = v.store.insert(Incoming {
            generation: 0,
            topic: "big".into(),
            payload: vec![b'x'; 200 * 1024].into(),
            qos: Qos::AtMostOnce,
            retain: false,
            props: MsgProps::default(),
            received_at: std::time::SystemTime::UNIX_EPOCH,
            protocol: Protocol::V5,
            seq: 0,
            fresh_tick: 0,
        });
        let Insert::Stored(id) = r else {
            panic!("not stored");
        };
        v.select(id, v.gate.generation(), v.store.epoch(), false, cx);
    });
    cx.update(|w, cx| {
        w.draw(cx).clear(cx);
    });
    wait(cx, "the text", |cx| {
        cx.update(|w, cx| {
            w.draw(cx).clear(cx);
        });
        cx.debug_bounds("show-more").is_some()
    });
    let pane = cx.debug_bounds("details-pane").expect("details pane");
    let button = cx.debug_bounds("show-more").expect("Show more");
    assert!(
        button.right() <= pane.right() && button.left() >= pane.left(),
        "Show more {button:?} is outside the pane {pane:?}"
    );
}

/// Two messages of one topic can share the receive time and the size. A History row must still
/// show its own message. It needs no broker: the test fills the store itself.
#[gpui_kit::test]
fn a_history_row_shows_its_own_message_when_time_and_size_are_equal(cx: &mut TestAppContext) {
    use super::details::DetailTab;
    use navigator_core::net::Protocol;
    use navigator_core::store::Insert;
    use navigator_core::{Incoming, MsgProps, Qos};
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    let seqs = nav.update(cx, |v, cx| {
        let at = std::time::SystemTime::UNIX_EPOCH;
        let mut id = None;
        for text in ["aa", "bb"] {
            let r = v.store.insert(Incoming {
                generation: 0,
                topic: "t".into(),
                payload: text.into(),
                qos: Qos::AtMostOnce,
                retain: false,
                props: MsgProps::default(),
                received_at: at,
                protocol: Protocol::V5,
                seq: 0,
                fresh_tick: 0,
            });
            let Insert::Stored(n) = r else {
                panic!("not stored");
            };
            id = Some(n);
        }
        let id = id.expect("node");
        v.select(id, v.gate.generation(), v.store.epoch(), false, cx);
        v.pane.update(cx, |p, cx| {
            p.insp.tab = DetailTab::History;
            cx.notify();
        });
        // Newest first.
        v.store.history_seq(id).map(|(q, _)| q).collect::<Vec<_>>()
    });
    cx.run_until_parked();
    // What the pane renders, and what a palette action would act on.
    let state = |cx: &mut VisualTestContext, text: &'static str| {
        wait(cx, "the formatted payload", |cx| {
            nav.read_with(cx, |v, cx| v.pane.read(cx).insp.full == text)
        });
        nav.read_with(cx, |v, cx| {
            (
                v.pane.read(cx).insp.full.clone(),
                v.palette_target(cx),
                v.shown(cx).map(|s| s.msg.payload),
            )
        })
    };
    // The older row, then the newer one: equal time and size, so a key that ignores the
    // identity would keep the render of the first.
    click(cx, Box::leak(format!("hist-{}", seqs[1]).into_boxed_str()));
    let (text_a, target_a, shown_a) = state(cx, "aa");
    assert_eq!(&shown_a.expect("shown")[..], b"aa");
    assert_eq!(text_a, "aa");
    show_history_tab(cx, &nav);
    cx.run_until_parked();
    click(cx, Box::leak(format!("hist-{}", seqs[0]).into_boxed_str()));
    let (_, target_b, shown_b) = state(cx, "bb");
    assert_eq!(&shown_b.expect("shown")[..], b"bb");
    assert!(
        target_a != target_b,
        "a palette action must not act on the other message"
    );
    // The equal time must not hide the way back to the latest value. The newest row is the
    // latest message itself, so pick the older row again.
    show_history_tab(cx, &nav);
    cx.run_until_parked();
    click(cx, Box::leak(format!("hist-{}", seqs[1]).into_boxed_str()));
    click(cx, "show-latest");
    let shown = nav.read_with(cx, |v, cx| v.shown(cx).expect("shown").msg.payload.clone());
    assert_eq!(&shown[..], b"bb");
    // The History copy of a big latest value is cut. Picking it must offer the full value.
    let big_seq = nav.update(cx, |v, cx| {
        let r = v.store.insert(Incoming {
            generation: 0,
            topic: "big".into(),
            payload: vec![b'x'; 200 * 1024].into(),
            qos: Qos::AtMostOnce,
            retain: false,
            props: MsgProps::default(),
            received_at: std::time::SystemTime::UNIX_EPOCH,
            protocol: Protocol::V5,
            seq: 0,
            fresh_tick: 0,
        });
        let Insert::Stored(id) = r else {
            panic!("not stored");
        };
        v.select(id, v.gate.generation(), v.store.epoch(), false, cx);
        v.pane.update(cx, |p, cx| {
            p.insp.tab = DetailTab::History;
            cx.notify();
        });
        v.store.history_seq(id).next().expect("entry").0
    });
    cx.run_until_parked();
    // The row is wider than the window (a 120 character preview): click near its left edge.
    let sel: &'static str = Box::leak(format!("hist-{big_seq}").into_boxed_str());
    let at = cx.debug_bounds(sel).expect("History row").origin;
    cx.simulate_click(at + gpui_kit::point(px(20.), px(10.)), Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("show-latest").is_some());
}

/// A key press that a focused button turns into a click: the click comes on the key up, and
/// `simulate_keystrokes` sends the key down only.
fn press(cx: &mut VisualTestContext, key: &'static str) {
    use gpui_kit::{KeyDownEvent, KeyUpEvent, Keystroke};
    let keystroke = Keystroke::parse(key).expect("key").clone();
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(KeyUpEvent { keystroke });
    cx.run_until_parked();
}

type Probe = (Option<&'static str>, Vec<&'static str>, [bool; 2], String);

/// What the open connection sheet shows: see `ConnectionSheet::probe`.
fn sheet_probe(cx: &mut VisualTestContext, nav: &Entity<Navigator>) -> Probe {
    let sheet = open_sheet(cx, nav);
    cx.update(|w, cx| sheet.read(cx).probe(w, cx))
}

fn open_sheet(
    cx: &mut VisualTestContext,
    nav: &Entity<Navigator>,
) -> Entity<crate::connections::ConnectionSheet> {
    nav.read_with(cx, |v, _| v.sheet.clone().and_then(|s| s.upgrade()))
        .expect("the sheet is open")
}

/// Opens the sheet with Ctrl+N, types a name, a host and the port of the test Mosquitto (a
/// default port could reach a broker on the machine), and leaves the focus in the port.
fn new_sheet(cx: &mut VisualTestContext, nav: &Entity<Navigator>) {
    cx.simulate_keystrokes("secondary-n");
    cx.run_until_parked();
    cx.simulate_input("n");
    cx.simulate_keystrokes("tab secondary-a");
    cx.simulate_input("localhost");
    cx.simulate_keystrokes("tab secondary-a");
    cx.simulate_input("18830");
    assert_eq!(sheet_probe(cx, nav).0, Some("port"));
}

/// The checks of the connection sheet with the keyboard. It needs no broker.
#[gpui_kit::test]
fn the_connection_sheet_checks_its_fields_saves_and_connects(cx: &mut TestAppContext) {
    wrong_field_checks(cx);
    certificate_checks(cx);
    password_removal_checks(cx);
}

/// Enter in a text field checks the form like "Save and connect": a wrong Will delay in the
/// closed Advanced section opens it and takes the focus, and the field below the visible part of
/// the sheet scrolls into view.
fn wrong_field_checks(cx: &mut TestAppContext) {
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    new_sheet(cx, &nav);
    let sheet = open_sheet(cx, &nav);
    cx.update(|w, cx| sheet.update(cx, |s, cx| s.make_invalid(true, w, cx)));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let (focus, errors, open, _) = sheet_probe(cx, &nav);
    assert_eq!(errors, ["will.delay_secs"]);
    assert_eq!(open, [true, false], "Advanced must open");
    assert_eq!(focus, Some("will.delay_secs"));
    // The test window draws on a refresh only: one more draw for each frame that is needed.
    for _ in 0..2 {
        cx.run_until_parked();
        cx.update(|w, _| w.refresh());
    }
    cx.run_until_parked();
    let field = cx
        .debug_bounds("field:will.delay_secs")
        .expect("the Will delay field is drawn");
    // The title bar of the sheet is above 40 px and the footer is below `window - 60 px`.
    let window = cx.update(|w, _| w.viewport_size());
    assert!(
        field.top() > px(40.) && field.bottom() < window.height - px(60.),
        "the field is outside the visible part of the sheet: {field:?}"
    );
}

/// A certificate without a key blocks Save with TLS: the section opens and the "Choose…" of the
/// key has the focus.
/// TCP does not use the certificate: the same draft then saves, and Enter starts the connect
/// (without a broker it ends in a failure; the test checks the save and the start).
fn certificate_checks(cx: &mut TestAppContext) {
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    new_sheet(cx, &nav);
    let sheet = open_sheet(cx, &nav);
    cx.update(|w, cx| sheet.update(cx, |s, cx| s.make_invalid(false, w, cx)));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let (focus, errors, open, _) = sheet_probe(cx, &nav);
    assert_eq!(errors, ["client_cert"]);
    assert!(open[1], "the Client certificate section must open");
    assert_eq!(focus, Some("client_key"));
    // The handle belongs to a rendered button: Enter presses it and opens the file prompt.
    press(cx, "enter");
    assert!(
        cx.did_prompt_for_paths(),
        "the focused handle is not the Choose button"
    );
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    assert!(nav.read_with(cx, |v, _| {
        !v.settings.profiles.iter().any(|p| p.name == "n")
            && !v.connecting()
            && v.status.state == ConnState::Disconnected
    }));
    // The sheet slides in: a click needs the buttons in their place.
    settle_dialog(cx);
    click(cx, "transport-TCP");
    settle_dialog(cx);
    click(cx, "field:name");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let saved = nav.read_with(cx, |v, _| {
        v.settings
            .profiles
            .iter()
            .any(|p| p.name == "n" && p.host == "localhost" && p.transport == Transport::Tcp)
    });
    assert!(saved, "a half certificate blocked a TCP save");
    assert!(
        nav.read_with(cx, |v, _| v.connecting()
            || v.status.state != ConnState::Disconnected),
        "Enter saved but did not start the connect"
    );
}

/// New text in the password field cancels "Remove the saved password". The box is off while
/// the field has text, so the text never wins in silence.
fn password_removal_checks(cx: &mut TestAppContext) {
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    let id = nav.read_with(cx, |v, _| v.settings.profiles[0].id);
    cx.update(|w, cx| nav.update(cx, |v, cx| v.open_sheet(Some(id), false, w, cx)));
    cx.run_until_parked();
    let sheet = open_sheet(cx, &nav);
    let boxes = |cx: &mut VisualTestContext| cx.update(|_, cx| sheet.read(cx).removal_boxes());
    let hint = |cx: &mut VisualTestContext| cx.update(|_, cx| sheet.read(cx).password_hint());
    assert_eq!(hint(cx), "Empty: keep the saved password");
    click(cx, "clear-password");
    assert_eq!(boxes(cx), [true, false]);
    assert_eq!(hint(cx), "Empty: remove the saved password");
    cx.update(|w, cx| sheet.update(cx, |s, cx| s.focus_password(w, cx)));
    cx.simulate_input("x");
    assert_eq!(
        boxes(cx),
        [false, false],
        "the new text must cancel the removal"
    );
    // The box is off now. A click on it does nothing.
    click(cx, "clear-password");
    assert_eq!(boxes(cx), [false, false]);
}

/// One main key for each platform: Cmd on macOS, Ctrl elsewhere. On Windows and Linux the Cmd
/// key is the Super key, and no shortcut may use it.
fn the_key_bindings_use_the_main_key_of_the_platform(cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        let keymap = cx.key_bindings();
        let keymap = keymap.borrow();
        let mac = cfg!(target_os = "macos");
        let mut mains = 0;
        for b in keymap.bindings() {
            if !b.action().name().starts_with("navigator_ui::") {
                continue;
            }
            let m = b.keystrokes()[0].as_keystroke().modifiers;
            if m.control || m.platform {
                mains += 1;
                assert!(
                    m.platform == mac && m.control != mac,
                    "{} is bound with the wrong main key: {:?}",
                    b.action().name(),
                    b.keystrokes()
                );
            }
        }
        assert!(mains >= 6, "the shortcuts are missing: {mains}");
    });
}

/// The shortcut text is read from the key bindings, so the text and the key cannot differ: the
/// menus, the tooltip, the composer hint and the palette all use it.
fn shortcut_text_comes_from_the_key_bindings(cx: &mut VisualTestContext) {
    use super::commands::bound_action;
    use super::{CONTEXT, OpenPalette, shortcut_text};
    let main = if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl+"
    };
    cx.update(|w, _| {
        assert_eq!(
            shortcut_text(&OpenPalette, Some(CONTEXT), w).as_deref(),
            Some(format!("{main}K").as_str())
        );
        // The palette commands that the keymap binds. Each one must show its shortcut.
        // The key text comes from the formatter of the platform, as in the palette.
        let kbd = |spec: &str| {
            let m = if cfg!(target_os = "macos") {
                "cmd"
            } else {
                "ctrl"
            };
            let k = gpui_kit::Keystroke::parse(format!("{m}-{spec}").leak()).expect("key");
            gpui_kit::component::kbd::Kbd::format(&k)
        };
        let expected = [
            ("new-connection", kbd("n")),
            ("view-messages", kbd("1")),
            ("view-tree", kbd("2")),
            ("focus-filter", kbd("f")),
            ("send", kbd("enter")),
            ("new-message", kbd("shift-n")),
            ("quit", kbd("q")),
        ];
        let mut texts = Vec::new();
        for e in crate::palette::COMMANDS {
            let bound = bound_action(e.cmd);
            let key = expected.iter().find(|(id, _)| *id == e.id);
            assert_eq!(
                bound.is_some(),
                key.is_some(),
                "the mapping of {} in bound_action is wrong",
                e.id
            );
            if let (Some((action, context)), Some((_, key))) = (bound, key) {
                let text = shortcut_text(action.as_ref(), context, w);
                // The exact key of each command: a swapped mapping shows the other key.
                assert_eq!(
                    text.as_deref(),
                    Some(key.as_str()),
                    "wrong shortcut for {}",
                    e.id
                );
                texts.extend(text);
            }
        }
        // Each listed command was seen, and no two commands share a shortcut.
        assert_eq!(texts.len(), expected.len(), "a listed command is missing");
        texts.sort();
        texts.dedup();
        assert_eq!(texts.len(), expected.len(), "two commands share a shortcut");
    });
}

/// Opens the composer of an MQTT 5 profile (the properties are for MQTT 5) and adds `n` user
/// property rows. The window is active: focus-in events run only in an active window.
fn composer_with_user_rows(
    cx: &mut TestAppContext,
    n: usize,
) -> (VisualTestContext, Entity<Navigator>) {
    use crate::composer::PropKind;
    let (mut cx, nav) = open(cx);
    cx.update(|_, cx| {
        nav.update(cx, |v, _| {
            v.settings.profiles[0].protocol = navigator_core::net::Protocol::V5;
            v.profile = v.settings.profiles.first().cloned();
        })
    });
    cx.update(|w, _| w.activate_window());
    // A low window shows few rows, so a few rows are enough to leave some unbuilt.
    cx.simulate_resize(size(px(1400.), px(500.)));
    cx.simulate_keystrokes("secondary-shift-n");
    for _ in 0..n {
        cx.update(|w, cx| {
            nav.update(cx, |v, cx| {
                v.comp.update(cx, |c, cx| c.add_prop(PropKind::User, w, cx))
            })
        });
        cx.run_until_parked();
    }
    (cx, nav)
}

/// Three frames: a focus move or a resize needs more than one to settle.
fn settle(cx: &mut VisualTestContext) {
    for _ in 0..3 {
        cx.update(|w, _| w.refresh());
        cx.run_until_parked();
    }
}

/// Rows far from the viewport are empty boxes: a focus move draws the whole window, and each input
/// costs time in every frame. Shift+Tab walks up from the last row to the first one, the draw
/// count stays small, and the area follows the focus: it shows the last row first, and the
/// focused first row at the end (the least scroll). A window that gets taller shows more rows,
/// and the first frame after the resize must build them all: the scroll area still has its old
/// size in that frame. (The walks up and down run one after the other in one test, each in its
/// own window, with few rows: the draw cost grows with the square of the row count.)
#[gpui_kit::test]
#[cfg_attr(
    feature = "broker-tests",
    ignore = "local tier: layout and focus detail"
)]
fn tab_walks_through_rows_that_are_not_built_and_the_area_follows(cx: &mut TestAppContext) {
    walk_up(cx);
    walk_down(cx);
}

/// The number of user property rows of the walk tests: the least number for which a window of
/// 1400 x 500 does not build every row.
const WALK_ROWS: usize = 10;

fn walk_up(cx: &mut TestAppContext) {
    const ROWS: usize = WALK_ROWS;
    let (mut cx, nav) = composer_with_user_rows(cx, ROWS);
    let cx = &mut cx;
    settle(cx);
    let drawn = |cx: &mut VisualTestContext| nav.read_with(cx, |v, c| v.comp.read(c).drawn_rows());
    let offset =
        |cx: &mut VisualTestContext| nav.read_with(cx, |v, c| v.comp.read(c).props_offset());
    assert!(drawn(cx) < ROWS, "all {ROWS} rows were built");
    assert!(offset(cx) < px(0.), "the area must show the last row");
    let first = nav.read_with(cx, |v, c| v.comp.read(c).first_user_row_focus());
    let mut steps = 0;
    while !cx.update(|w, cx| first.contains_focused(w, cx)) {
        steps += 1;
        assert!(steps < 6 * ROWS, "shift-tab did not reach the first row");
        cx.simulate_keystrokes("shift-tab");
        settle(cx);
        assert!(
            drawn(cx) < ROWS,
            "all {ROWS} rows were built after shift-tab"
        );
    }
    // The Name and Value captions (about 28 px) are above the first row: the least scroll shows
    // the row.
    assert!(
        offset(cx) <= px(0.) && offset(cx) >= px(-30.),
        "the area must show the focused first row: {:?}",
        offset(cx)
    );

    // A taller window: the rows far from the top are built in the first frame after the resize.
    // The focus is in the last row, which the scroll to the top hides.
    cx.simulate_resize(size(px(1400.), px(600.)));
    settle(cx);
    let last_value = nav.read_with(cx, |v, c| v.comp.read(c).last_user_value());
    cx.update(|w, cx| last_value.update(cx, |i, cx| i.focus(w, cx)));
    settle(cx);
    nav.update(cx, |v, cx| {
        v.comp.update(cx, |c, _| c.scroll_props_to_top())
    });
    settle(cx);
    cx.simulate_resize(size(px(1400.), px(1100.)));
    settle(cx);
    // The frame with the new height ran inside `simulate_resize`.
    let first_frame = nav.read_with(cx, |v, c| v.comp.read(c).resized_rows());
    let shown = drawn(cx);
    assert!(
        first_frame >= shown,
        "the first frame built {first_frame} rows, the window shows {shown}"
    );
}

/// Tab walks down from the first row through all rows to the last one, the draw count stays small,
/// and the area follows the focus. The user then scrolls away from the focused last row:
/// Shift+Tab still goes to the row before it.
fn walk_down(cx: &mut TestAppContext) {
    const ROWS: usize = WALK_ROWS;
    let (mut cx, nav) = composer_with_user_rows(cx, ROWS);
    let cx = &mut cx;
    settle(cx);
    let drawn = |cx: &mut VisualTestContext| nav.read_with(cx, |v, c| v.comp.read(c).drawn_rows());
    // The new rows took the focus. Go to the first row, with the area at the top.
    let first = nav.read_with(cx, |v, c| v.comp.read(c).first_user_row_focus());
    let last = nav.read_with(cx, |v, c| v.comp.read(c).last_user_row_focus());
    nav.update(cx, |v, cx| {
        v.comp.update(cx, |c, _| c.scroll_props_to_top())
    });
    settle(cx);
    cx.update(|w, cx| first.focus(w, cx));
    settle(cx);
    assert!(
        cx.update(|w, cx| first.contains_focused(w, cx)),
        "the first row has no focus"
    );
    let mut steps = 0;
    while !cx.update(|w, cx| last.contains_focused(w, cx)) {
        steps += 1;
        assert!(steps < 6 * ROWS, "tab did not reach the last row");
        cx.simulate_keystrokes("tab");
        settle(cx);
        assert!(drawn(cx) < ROWS, "all {ROWS} rows were built after tab");
    }
    assert!(
        nav.read_with(cx, |v, c| v.comp.read(c).props_offset()) <= px(0.),
        "tab: bad offset"
    );
    assert!(nav.read_with(cx, |v, c| v.comp.read(c).last_user_row_in_view()));
    // The user scrolls away from the focused last row: Shift+Tab still goes to the row before it.
    let last_value = nav.read_with(cx, |v, c| v.comp.read(c).last_user_value());
    cx.update(|w, cx| last_value.update(cx, |i, cx| i.focus(w, cx)));
    nav.update(cx, |v, cx| {
        v.comp.update(cx, |c, _| c.scroll_props_to_top())
    });
    settle(cx);
    let before = nav.read_with(cx, |v, c| v.comp.read(c).user_row_focus(ROWS - 2));
    for _ in 0..6 {
        if !cx.update(|w, cx| last.contains_focused(w, cx)) {
            break;
        }
        cx.simulate_keystrokes("shift-tab");
        settle(cx);
    }
    assert!(
        cx.update(|w, cx| before.contains_focused(w, cx)),
        "Shift+Tab skipped the rows before the last row"
    );
}

/// Any control of a user property row scrolls the row into view when the focus enters the row, not
/// only the inputs: Shift+Tab from "Add property" reaches a control of the last row (the Remove
/// button in a wide pane). A hidden Remove button must not keep the focus (Enter would delete a
/// row out of view).
#[gpui_kit::test]
fn shift_tab_to_a_hidden_remove_button_scrolls_to_its_row(cx: &mut TestAppContext) {
    use crate::composer::PropKind;
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    cx.update(|_, cx| {
        nav.update(cx, |v, _| {
            v.settings.profiles[0].protocol = navigator_core::net::Protocol::V5;
            v.profile = v.settings.profiles.first().cloned();
        })
    });
    // Focus-in events run only in an active window.
    cx.update(|w, _| w.activate_window());
    cx.simulate_keystrokes("secondary-shift-n");
    for _ in 0..12 {
        cx.update(|w, cx| {
            nav.update(cx, |v, cx| {
                v.comp.update(cx, |c, cx| c.add_prop(PropKind::User, w, cx))
            })
        });
        cx.run_until_parked();
    }
    let draw = |cx: &mut VisualTestContext| {
        for _ in 0..3 {
            cx.update(|w, _| w.refresh());
            cx.run_until_parked();
        }
    };
    draw(cx);
    // From the last Value, Tab leaves the row (the order of the controls depends on the layout).
    // Then Shift+Tab comes back into the row from outside. A narrow window stacks the rows.
    for width in [1400., 700.] {
        cx.simulate_resize(size(px(width), px(900.)));
        draw(cx);
        let last = nav.read_with(cx, |v, c| v.comp.read(c).last_user_value());
        cx.update(|w, cx| last.update(cx, |i, cx| i.focus(w, cx)));
        let row = nav.read_with(cx, |v, c| v.comp.read(c).last_user_row_focus());
        for _ in 0..6 {
            if !cx.update(|w, cx| row.contains_focused(w, cx)) {
                break;
            }
            cx.simulate_keystrokes("tab");
        }
        assert!(
            !cx.update(|w, cx| row.contains_focused(w, cx)),
            "Tab did not leave the last row at {width} px"
        );
        nav.update(cx, |v, cx| {
            v.comp.update(cx, |c, _| c.scroll_props_to_top())
        });
        draw(cx);
        assert_eq!(
            nav.read_with(cx, |v, c| v.comp.read(c).props_offset()),
            px(0.)
        );
        cx.simulate_keystrokes("shift-tab");
        draw(cx);
        assert!(cx.update(|w, cx| row.contains_focused(w, cx)));
        assert!(
            nav.read_with(cx, |v, c| v.comp.read(c).props_offset()) < px(0.),
            "the area did not show the last row at {width} px"
        );
        assert!(
            nav.read_with(cx, |v, c| v.comp.read(c).last_user_row_in_view()),
            "the last row is not in the viewport at {width} px"
        );
        if width > 1000. {
            // The wide order: Remove is the last control of the row.
            let remove = nav.read_with(cx, |v, c| v.comp.read(c).last_user_remove_focus());
            assert!(
                cx.update(|w, _| remove.is_focused(w)),
                "Remove has no focus"
            );
        }
    }
    // A move from Value to "Send empty", and from there to Remove, stays inside the row. The row
    // is scrolled away before each step.
    cx.simulate_resize(size(px(1400.), px(900.)));
    draw(cx);
    let last = nav.read_with(cx, |v, c| v.comp.read(c).last_user_value());
    cx.update(|w, cx| last.update(cx, |i, cx| i.focus(w, cx)));
    for step in ["Send empty", "Remove"] {
        nav.update(cx, |v, cx| {
            v.comp.update(cx, |c, _| c.scroll_props_to_top())
        });
        draw(cx);
        assert!(!nav.read_with(cx, |v, c| v.comp.read(c).last_user_row_in_view()));
        cx.simulate_keystrokes("tab");
        draw(cx);
        assert!(
            nav.read_with(cx, |v, c| v.comp.read(c).last_user_row_in_view()),
            "the row is not in view after Tab to {step}"
        );
    }
    let remove = nav.read_with(cx, |v, c| v.comp.read(c).last_user_remove_focus());
    assert!(
        cx.update(|w, _| remove.is_focused(w)),
        "Remove has no focus"
    );
    // A new standard field is at the top of the area: the area scrolls there. Payload format has
    // no input to focus.
    for kind in [PropKind::ContentType, PropKind::PayloadFormat] {
        cx.update(|w, cx| {
            nav.update(cx, |v, cx| {
                v.comp.update(cx, |c, cx| c.add_prop(PropKind::User, w, cx))
            })
        });
        draw(cx);
        assert!(nav.read_with(cx, |v, c| v.comp.read(c).props_offset()) < px(0.));
        cx.update(|w, cx| {
            nav.update(cx, |v, cx| {
                v.comp.update(cx, |c, cx| c.add_prop(kind, w, cx))
            })
        });
        draw(cx);
        assert_eq!(
            nav.read_with(cx, |v, c| v.comp.read(c).props_offset()),
            px(0.),
            "{kind:?}"
        );
    }
}

/// Tab and Shift+Tab to a MIDDLE property row that the area hides scroll the least: the kit and
/// the composer must not both scroll. Coming from above, the row bottom is at the viewport
/// bottom. Coming from below, the row top is at the viewport top.
#[gpui_kit::test]
#[cfg_attr(
    feature = "broker-tests",
    ignore = "local tier: layout and focus detail"
)]
fn tab_to_a_middle_row_scrolls_the_least(cx: &mut TestAppContext) {
    const ROWS: usize = WALK_ROWS;
    let (mut cx, nav) = composer_with_user_rows(cx, ROWS);
    let cx = &mut cx;
    settle(cx);
    let state = |cx: &mut VisualTestContext, i: usize| {
        nav.read_with(cx, |v, c| {
            let c = v.comp.read(c);
            let (b, view) = c.user_row_and_view(i);
            (b, view, c.props_offset())
        })
    };
    let has_focus = |cx: &mut VisualTestContext, i: usize| {
        let h = nav.read_with(cx, |v, c| v.comp.read(c).user_row_focus(i));
        cx.update(|w, cx| h.contains_focused(w, cx))
    };
    // Down: from the top, Tab through the rows.
    nav.update(cx, |v, cx| {
        v.comp.update(cx, |c, _| c.scroll_props_to_top())
    });
    settle(cx);
    let first = nav.read_with(cx, |v, c| v.comp.read(c).first_user_row_focus());
    cx.update(|w, cx| first.focus(w, cx));
    settle(cx);
    let mut scrolled = [None::<(gpui::Pixels, gpui::Pixels)>; ROWS];
    for dir in ["tab", "shift-tab"] {
        let mut steps = 0;
        let mut row = if dir == "tab" { 0 } else { ROWS - 1 };
        if dir == "shift-tab" {
            let last = nav.read_with(cx, |v, c| v.comp.read(c).last_user_row_focus());
            cx.update(|w, cx| last.focus(w, cx));
            settle(cx);
        }
        while steps < 6 * ROWS {
            steps += 1;
            let before = state(cx, row).2;
            cx.simulate_keystrokes(dir);
            settle(cx);
            let Some(now) = (0..ROWS).find(|&i| has_focus(cx, i)) else {
                break;
            };
            let (b, view, after) = state(cx, now);
            let b = b.expect("the focused row is drawn");
            assert!(
                b.top() >= view.top() - px(1.) && b.bottom() <= view.bottom() + px(1.),
                "{dir}: row {now} is not fully visible: {b:?} in {view:?}"
            );
            // A middle row that made the area scroll: the least distance aligns one edge.
            if now != row && now > 0 && now < ROWS - 1 && after != before {
                let gap = if dir == "tab" {
                    view.bottom() - b.bottom()
                } else {
                    b.top() - view.top()
                };
                scrolled[now] = Some((before, after));
                assert!(
                    gap.abs() <= px(1.),
                    "{dir}: row {now} scrolled {before:?} -> {after:?}, edge gap {gap:?}"
                );
            }
            row = now;
        }
        assert!(
            scrolled.iter().any(Option::is_some),
            "{dir}: no middle row made the area scroll"
        );
        scrolled = [None; ROWS];
    }
}

/// The rows of the saved connections are in the Tab order. Enter presses the row with the focus
/// and Down moves to the next row.
#[gpui_kit::test]
fn the_connection_rows_work_with_the_keyboard(cx: &mut TestAppContext) {
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    cx.simulate_keystrokes("secondary-n");
    cx.run_until_parked();
    assert_eq!(sheet_probe(cx, &nav).3, "New connection");
    // From the name field: back to the "New connection" row, then to the saved profile.
    cx.simulate_keystrokes("shift-tab shift-tab");
    press(cx, "enter");
    assert_eq!(sheet_probe(cx, &nav).3, "Edit gui round trip");
    cx.simulate_keystrokes("down");
    press(cx, "enter");
    assert_eq!(sheet_probe(cx, &nav).3, "New connection");
}

/// The focus returns to its button when a menu or a sheet closes. One window; the last step
/// deletes the only saved profile, so it runs last.
#[gpui_kit::test]
fn the_focus_returns_to_its_button_when_a_menu_or_a_sheet_closes(cx: &mut TestAppContext) {
    let (mut cx, nav) = open(cx);
    escape_in_a_menu_returns_the_focus_to_its_button(&mut cx, &nav);
    escape_and_discard_in_the_sheet_from_the_connection_menu_focus_the_menu_button(&mut cx, &nav);
}

/// A sheet that opens from the connection menu returns the focus to the menu button on Escape.
/// "Discard changes" after Escape in the sheet does the same: the question dialog gives the focus
/// back late, and it must not win.
fn escape_and_discard_in_the_sheet_from_the_connection_menu_focus_the_menu_button(
    cx: &mut VisualTestContext,
    nav: &Entity<Navigator>,
) {
    use gpui_kit::component::WindowExt as _;
    // The last row is "Manage connections…", the third from the end is "Edit…".
    for (ups, title) in [("end up up", "Edit"), ("end", "Manage")] {
        click(cx, "connection-menu");
        cx.run_until_parked();
        cx.simulate_keystrokes(ups);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(
            sheet_probe(cx, nav).3.starts_with("Edit"),
            "the sheet did not open ({title})"
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        let handle = nav.read_with(cx, |v, _| v.menu_focus.clone());
        assert!(
            cx.update(|w, _| handle.is_focused(w)),
            "the menu button has no focus after the sheet closes ({title})"
        );
        // The same sheet with a change: Escape asks, and Discard closes it.
        click(cx, "connection-menu");
        cx.run_until_parked();
        cx.simulate_keystrokes(ups);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.simulate_input("x");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        confirm_question(cx);
        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        let handle = nav.read_with(cx, |v, _| v.menu_focus.clone());
        assert!(
            cx.update(|w, _| handle.is_focused(w)),
            "the menu button has no focus after Discard ({title})"
        );
    }
    // A field of the Advanced section has the focus and the draft has a change. New connection
    // asks, and Discard collapses the section: the dialog gives the focus back to a field that is
    // gone. The root must not take the focus behind the sheet, and the focus must not stay on
    // the field: it goes to the name field of the sheet.
    click(cx, "connection-menu");
    cx.run_until_parked();
    cx.simulate_keystrokes("end up up enter");
    cx.run_until_parked();
    let sheet = open_sheet(cx, nav);
    cx.update(|w, cx| sheet.update(cx, |s, cx| s.make_invalid(true, w, cx)));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(sheet_probe(cx, nav).0, Some("will.delay_secs"));
    cx.simulate_input("5");
    cx.update(|w, cx| sheet.update(cx, |s, cx| s.new_row_for_test(w, cx)));
    cx.run_until_parked();
    draw_twice(cx);
    assert!(
        cx.update(|w, cx| w.has_active_dialog(cx)),
        "no Discard question"
    );
    confirm_question(cx);
    settle_dialog(cx);
    let name = sheet.read_with(cx, |s, cx| s.focus_target(cx));
    let root = nav.read_with(cx, |v, _| v.root_focus.clone());
    assert!(
        cx.update(|w, _| name.is_focused(w) && !root.is_focused(w)),
        "the focus is not in the sheet after Discard"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    // Delete the only saved profile from the open sheet. The Delete button is gone after that,
    // and the dialog gives the focus back to it. The root must not take the focus behind the
    // sheet: the focus goes to the sheet (the name field), so Escape still closes the sheet.
    click(cx, "connection-menu");
    cx.run_until_parked();
    cx.simulate_keystrokes("end up up enter");
    cx.run_until_parked();
    draw_twice(cx);
    click(cx, "sheet-delete");
    cx.run_until_parked();
    draw_twice(cx);
    confirm_question(cx);
    // A Tab while the closed question has not given the focus back yet starts from nothing, and
    // can go to a control of the window behind the sheet. The focus must go to the sheet at
    // once (no wait for the restore), so that Escape right after still closes the sheet.
    cx.simulate_keystrokes("tab");
    cx.executor().advance_clock(Duration::from_millis(20));
    cx.run_until_parked();
    cx.update(|w, cx| w.draw(cx).clear(cx));
    assert!(nav.read_with(cx, |v, _| v.settings.profiles.is_empty()));
    let sheet = open_sheet(cx, nav);
    let name = sheet.read_with(cx, |s, cx| s.focus_target(cx));
    let root = nav.read_with(cx, |v, _| v.root_focus.clone());
    assert!(
        cx.update(|w, _| name.is_focused(w) && !root.is_focused(w)),
        "the focus is not in the sheet after Delete"
    );
    cx.simulate_keystrokes("escape");
    settle_dialog(cx);
    assert!(
        !cx.update(|w, cx| w.has_active_sheet(cx)),
        "Escape did not close the sheet after Delete"
    );
}

/// Escape in a menu returns the focus to the button that opened it, not to the window root.
/// The next Tab then continues from the button. The same for the menus of the composer:
/// "Composer actions" and "Add property".
fn escape_in_a_menu_returns_the_focus_to_its_button(
    cx: &mut VisualTestContext,
    nav: &Entity<Navigator>,
) {
    use crate::composer::PropKind;
    for button in ["settings", "connection-menu"] {
        click(cx, button);
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        let handle = nav.read_with(cx, |v, _| match button {
            "settings" => v.settings_focus.clone(),
            _ => v.menu_focus.clone(),
        });
        assert!(
            cx.update(|w, _| handle.is_focused(w)),
            "Escape did not return the focus to {button}"
        );
        // The handle belongs to the button in the Tab order: Tab and Shift+Tab come back to it.
        cx.simulate_keystrokes("tab shift-tab");
        assert!(
            cx.update(|w, _| handle.is_focused(w)),
            "{button} is not in the Tab order"
        );
    }

    // The composer.
    cx.update(|_, cx| {
        nav.update(cx, |v, _| {
            v.settings.profiles[0].protocol = navigator_core::net::Protocol::V5;
            v.profile = v.settings.profiles.first().cloned();
        })
    });
    cx.simulate_keystrokes("secondary-shift-n");
    cx.update(|w, cx| {
        nav.update(cx, |v, cx| {
            v.comp.update(cx, |c, cx| c.add_prop(PropKind::User, w, cx))
        })
    });
    cx.run_until_parked();
    cx.update(|w, _| w.refresh());
    cx.run_until_parked();
    let handles = nav.read_with(cx, |v, c| v.comp.read(c).menu_buttons_focus());
    for (button, handle) in ["composer-more", "add-prop"].into_iter().zip(handles) {
        // The focus is in the payload, not on the button.
        cx.simulate_keystrokes("secondary-a");
        click(cx, button);
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(
            cx.update(|w, _| handle.is_focused(w)),
            "Escape did not return the focus to {button}"
        );
        // The handle belongs to the button in the Tab order: Tab and Shift+Tab come back to it.
        cx.simulate_keystrokes("tab shift-tab");
        assert!(
            cx.update(|w, _| handle.is_focused(w)),
            "{button} is not in the Tab order"
        );
    }
}

/// The composer measures its own width and stacks the property rows below the limit: a user row
/// has two lines in a narrow window. A window resize changes the stacking. The row with the focus
/// stays in view through the resizes, and when a result line that wraps takes room from the
/// Properties area.
#[gpui_kit::test]
#[cfg_attr(
    feature = "broker-tests",
    ignore = "local tier: layout and focus detail"
)]
fn the_composer_stacks_its_property_rows_from_its_own_width_and_keeps_the_focused_row_in_view(
    cx: &mut TestAppContext,
) {
    use crate::composer::PropKind;
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    cx.update(|_, cx| {
        nav.update(cx, |v, _| {
            v.settings.profiles[0].protocol = navigator_core::net::Protocol::V5;
            v.profile = v.settings.profiles.first().cloned();
        })
    });
    cx.update(|w, _| w.activate_window());
    cx.simulate_keystrokes("secondary-shift-n");
    for _ in 0..20 {
        cx.update(|w, cx| {
            nav.update(cx, |v, cx| {
                v.comp.update(cx, |c, cx| c.add_prop(PropKind::User, w, cx))
            })
        });
        cx.run_until_parked();
    }
    let draw = |cx: &mut VisualTestContext| {
        for _ in 0..6 {
            cx.update(|w, _| w.refresh());
            cx.run_until_parked();
        }
        let rem = cx.update(|w, _| w.rem_size());
        nav.read_with(cx, |v, c| {
            let p = v.comp.read(c);
            (
                p.rows_stacked(rem),
                p.last_user_row_height(),
                p.last_user_row_in_view(),
            )
        })
    };
    // The focus is in the last row (it is the last row of the area).
    let last = nav.read_with(cx, |v, c| v.comp.read(c).last_user_value());
    cx.update(|w, cx| last.update(cx, |i, cx| i.focus(w, cx)));
    let (stacked, wide, in_view) = draw(cx);
    assert!(!stacked && in_view, "a wide window");
    cx.simulate_resize(size(px(700.), px(900.)));
    let (stacked, narrow, in_view) = draw(cx);
    assert!(
        stacked && narrow > wide + px(10.),
        "a narrow window: {narrow:?} and {wide:?}"
    );
    assert!(
        in_view,
        "the row with the focus is not in view after the resize"
    );
    // A lower window gives the properties less height. The row with the focus stays in view.
    cx.simulate_resize(size(px(1400.), px(900.)));
    draw(cx);
    nav.update(cx, |v, cx| {
        v.comp.update(cx, |c, _| c.scroll_props_to_top())
    });
    let (_, _, in_view) = draw(cx);
    assert!(!in_view, "the row is scrolled away");
    cx.simulate_resize(size(px(1400.), px(600.)));
    let (_, _, in_view) = draw(cx);
    assert!(
        in_view,
        "the row with the focus is not in view in a low window"
    );
    cx.simulate_resize(size(px(1400.), px(900.)));
    let (stacked, again, in_view) = draw(cx);
    assert!(
        !stacked && again == wide && in_view,
        "a wide window again: {again:?}"
    );
    // A result line that wraps takes room from the Properties area while the composer stays at
    // its maximum height. The row with the focus stays in view.
    cx.simulate_resize(size(px(960.), px(600.)));
    let (_, _, in_view) = draw(cx);
    assert!(in_view, "the last row is in view first");
    let long = "The broker refused the message for a long reason. ".repeat(6);
    nav.update(cx, |v, cx| {
        v.comp.update(cx, |c, cx| c.set_composer_error(&long, cx))
    });
    let (_, _, in_view) = draw(cx);
    assert!(in_view, "the focused row is clipped by the result line");
}

/// A full composer (all the standard properties and many user properties) keeps its action row
/// above the status bar in a small window. The properties scroll inside the composer.
#[gpui_kit::test]
fn a_full_composer_keeps_the_publish_button_above_the_status_bar(cx: &mut TestAppContext) {
    use crate::composer::PropKind;
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    cx.update(|_, cx| {
        nav.update(cx, |v, _| {
            v.settings.profiles[0].protocol = navigator_core::net::Protocol::V5;
            v.profile = v.settings.profiles.first().cloned();
        })
    });
    cx.simulate_resize(size(px(960.), px(600.)));
    cx.simulate_keystrokes("secondary-shift-n");
    for kind in [
        PropKind::PayloadFormat,
        PropKind::ContentType,
        PropKind::ResponseTopic,
        PropKind::Correlation,
        PropKind::Expiry,
    ]
    .into_iter()
    .chain([PropKind::User; 20])
    {
        cx.update(|w, cx| {
            nav.update(cx, |v, cx| {
                v.comp.update(cx, |c, cx| c.add_prop(kind, w, cx))
            })
        });
        cx.run_until_parked();
    }
    for _ in 0..3 {
        cx.update(|w, _| w.refresh());
        cx.run_until_parked();
    }
    // The default zoom (16 px rem) and 150% zoom (24 px rem).
    for rem in [16., 24.] {
        // The zoom is the theme font size: a redraw sets the rem size from it.
        cx.update(|_, cx| gpui_kit::component::Theme::global_mut(cx).font_size = px(rem));
        for _ in 0..4 {
            cx.update(|w, _| w.refresh());
            cx.run_until_parked();
        }
        assert_eq!(
            cx.update(|w, _| w.rem_size()),
            px(rem),
            "the zoom is not in use"
        );
        let send = cx
            .debug_bounds("send")
            .expect("the Publish button is drawn");
        let composer = cx.debug_bounds("composer").expect("the composer is drawn");
        let window = cx.update(|w, _| w.viewport_size());
        let status = cx
            .debug_bounds("status-bar")
            .expect("the status bar is drawn");
        // The composer takes 55% of the window at the default zoom, and at 150% zoom the floor
        // (420 px). The status bar is below it.
        let most = if rem == 16. { 0.55 } else { 0.7 };
        assert!(
            composer.size.height <= window.height * most + px(1.)
                && composer.bottom() <= status.top()
                && send.bottom() <= composer.bottom(),
            "the composer is too tall at {rem} px: {composer:?}, Publish {send:?}, window {window:?}, status {status:?}"
        );
    }
}

/// The focus stays live when the details pane, the details sheet, a dialog or the History closes
/// or a resize hides them. One window. The last step leaves a dialog open, so it runs last. It
/// needs no broker.
#[gpui_kit::test]
fn the_focus_stays_live_when_the_details_and_the_dialogs_close(cx: &mut TestAppContext) {
    let (mut cx, nav) = open(cx);
    the_root_takes_the_focus_when_the_details_pane_closes(&mut cx, &nav);
    the_details_sheet_keeps_a_live_focus_when_the_history_has_no_list(&mut cx, &nav);
    enter_in_history_closes_it_at_once(&mut cx, &nav);
    a_resize_keeps_the_focus_in_an_open_dialog(&mut cx, &nav);
}

/// Enter in History closes it at once and the composer has the focus right away. The close
/// takes the focus (not the first row), so Enter does not recall that row. It needs no broker.
fn enter_in_history_closes_it_at_once(cx: &mut VisualTestContext, nav: &Entity<Navigator>) {
    use gpui_kit::component::WindowExt as _;
    cx.simulate_keystrokes("secondary-shift-n");
    cx.run_until_parked();
    cx.update(|w, cx| {
        w.draw(cx).clear(cx);
    });
    let before = cx
        .update(|w, cx| w.focused(cx))
        .expect("a control has the focus");
    use crate::composer::Draft;
    let comp = nav.read_with(cx, |v, _| v.comp.clone());
    comp.update(cx, |c, _| {
        c.add_sent_for_test(Draft {
            topic: "recalled/topic".into(),
            ..Draft::default()
        })
    });
    cx.update(|w, cx| comp.update(cx, |c, cx| c.open_history(w, cx)));
    cx.run_until_parked();
    // The first frame of the dialog moves the focus to its first control.
    draw_twice(cx);
    assert!(
        cx.update(|w, cx| w.has_active_dialog(cx)),
        "History is closed"
    );
    press(cx, "enter");
    // No clock advance: the close must not wait for the exit time.
    cx.run_until_parked();
    assert!(
        !cx.update(|w, cx| w.has_active_dialog(cx)),
        "History is still open"
    );
    assert!(
        cx.update(|w, _| before.is_focused(w)),
        "the composer has no focus right after Enter"
    );
    let topic = comp.read_with(cx, |c, cx| c.read_draft(cx).topic);
    assert_eq!(topic, "", "Enter recalled the first row");
}

/// The pane closes while a control inside it holds the focus (a resize hides it): the root takes
/// the focus. The same when the focus comes back to a control of a pane that is already gone
/// (a dialog closes after the resize). It needs no broker.
fn the_root_takes_the_focus_when_the_details_pane_closes(
    cx: &mut VisualTestContext,
    nav: &Entity<Navigator>,
) {
    use gpui_kit::Focusable as _;
    send_payload(cx, nav, b"{}".to_vec());
    let root = nav.read_with(cx, |v, _| v.root_focus.clone());
    let editor = nav.read_with(cx, |v, cx| {
        v.pane.read(cx).insp.editor.read(cx).focus_handle(cx)
    });
    for case in ["while the pane is open", "after the pane is gone"] {
        nav.update(cx, |v, cx| {
            v.details_open = true;
            cx.notify();
        });
        cx.update(|w, cx| {
            w.draw(cx).clear(cx);
        });
        if case.starts_with("while") {
            cx.update(|w, cx| editor.focus(w, cx));
            cx.update(|w, cx| {
                w.draw(cx).clear(cx);
            });
        }
        nav.update(cx, |v, cx| {
            v.details_open = false;
            cx.notify();
        });
        cx.update(|w, cx| {
            w.draw(cx).clear(cx);
        });
        if case.starts_with("after") {
            // The pane is not in the last frame now. The focus returns to the editor.
            cx.update(|w, cx| editor.focus(w, cx));
            nav.update(cx, |_, cx| cx.notify());
            cx.update(|w, cx| {
                w.draw(cx).clear(cx);
            });
        }
        cx.run_until_parked();
        assert!(
            cx.update(|w, _| root.is_focused(w)),
            "nothing has the focus after the pane closes ({case})"
        );
    }
}

/// A resize closes the details sheet while a dialog is open: the focus stays in the dialog and
/// does not go to the list under it. It needs no broker.
fn a_resize_keeps_the_focus_in_an_open_dialog(cx: &mut VisualTestContext, nav: &Entity<Navigator>) {
    use gpui_kit::component::WindowExt as _;
    cx.simulate_resize(size(px(700.), px(900.)));
    cx.update(|w, cx| nav.update(cx, |v, cx| v.open_details_sheet(w, cx)));
    cx.run_until_parked();
    cx.update(|w, cx| nav.update(cx, |v, cx| v.comp.update(cx, |c, cx| c.open_history(w, cx))));
    cx.run_until_parked();
    assert!(cx.update(|w, cx| w.has_active_dialog(cx)), "no dialog");
    let held = cx
        .update(|w, cx| w.focused(cx))
        .expect("the dialog has no focus");
    cx.simulate_resize(size(px(1400.), px(900.)));
    cx.run_until_parked();
    assert!(!nav.read_with(cx, |v, _| v.sheet_open), "the sheet is open");
    assert!(
        cx.update(|w, _| held.is_focused(w)),
        "the focus left the dialog"
    );
}

/// Opens the History tab of the details pane.
fn show_history_tab(cx: &mut VisualTestContext, nav: &Entity<Navigator>) {
    use super::details::DetailTab;
    let pane = nav.read_with(cx, |v, _| v.pane.clone());
    pane.update(cx, |p, cx| {
        p.insp.tab = DetailTab::History;
        cx.notify();
    });
}

/// Stores a message like a merge does (no selection): the main view gets a notify.
fn insert_msg(cx: &mut VisualTestContext, nav: &Entity<Navigator>, topic: &str, payload: &str) {
    use navigator_core::net::Protocol;
    use navigator_core::store::Insert;
    use navigator_core::{Incoming, MsgProps, Qos};
    nav.update(cx, |v, cx| {
        let r = v.store.insert(Incoming {
            generation: 0,
            topic: topic.into(),
            payload: payload.to_owned().into(),
            qos: Qos::AtMostOnce,
            retain: false,
            props: MsgProps::default(),
            received_at: std::time::SystemTime::UNIX_EPOCH,
            protocol: Protocol::V5,
            seq: 0,
            fresh_tick: 0,
        });
        let Insert::Stored(id) = r else {
            panic!("not stored");
        };
        if v.sel_topic.is_none() {
            v.select(id, v.gate.generation(), v.store.epoch(), false, cx);
        }
        cx.notify();
    });
}

/// Stores a retained message of `topic` and selects it (the retained flag makes "Delete retained message…"
/// show while connected).
#[cfg(feature = "broker-tests")]
fn insert_msg_retained(cx: &mut VisualTestContext, nav: &Entity<Navigator>, topic: &str) {
    use navigator_core::net::Protocol;
    use navigator_core::store::Insert;
    use navigator_core::{Incoming, MsgProps, Qos};
    nav.update(cx, |v, cx| {
        let r = v.store.insert(Incoming {
            generation: v.gate.generation(),
            topic: topic.into(),
            payload: "kept".into(),
            qos: Qos::AtMostOnce,
            retain: true,
            props: MsgProps::default(),
            received_at: std::time::SystemTime::UNIX_EPOCH,
            protocol: Protocol::V5,
            seq: 0,
            fresh_tick: 0,
        });
        let Insert::Stored(id) = r else {
            panic!("not stored");
        };
        v.select(id, v.gate.generation(), v.store.epoch(), false, cx);
        cx.notify();
    });
}

/// Two frames: the first one tells the pane about a change, the second one draws the pane.
fn draw_twice(cx: &mut VisualTestContext) {
    for _ in 0..2 {
        cx.update(|w, cx| {
            w.draw(cx).clear(cx);
        });
        cx.run_until_parked();
    }
}

fn pane_renders(cx: &mut VisualTestContext, nav: &Entity<Navigator>) -> usize {
    nav.read_with(cx, |v, cx| v.pane.read(cx).renders)
}

/// The pane is its own view: a new message of the shown topic draws it again. A flood on other
/// topics does not: gpui reuses its last frame. It needs no broker.
#[gpui_kit::test]
fn the_pane_draws_for_its_topic_and_not_for_other_topics(cx: &mut TestAppContext) {
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    insert_msg(cx, &nav, "t/shown", "aa");
    draw_twice(cx);
    wait(cx, "the text", |cx| {
        nav.read_with(cx, |v, cx| v.pane.read(cx).insp.full == "aa")
    });
    draw_twice(cx);
    let editor = nav.read_with(cx, |v, cx| v.pane.read(cx).insp.editor.clone());
    assert_eq!(cx.update(|_, cx| editor.read(cx).value().to_string()), "aa");
    let before = pane_renders(cx, &nav);
    assert!(before > 0);
    for i in 0..30 {
        insert_msg(cx, &nav, &format!("t/other/{i}"), "zz");
        draw_twice(cx);
    }
    assert_eq!(
        pane_renders(cx, &nav),
        before,
        "the pane drew for a message of another topic"
    );
    insert_msg(cx, &nav, "t/shown", "bb");
    draw_twice(cx);
    wait(cx, "the new text", |cx| {
        nav.read_with(cx, |v, cx| v.pane.read(cx).insp.full == "bb")
    });
    draw_twice(cx);
    assert!(pane_renders(cx, &nav) > before, "the pane did not draw");
    assert_eq!(cx.update(|_, cx| editor.read(cx).value().to_string()), "bb");
}

/// "Broker: Show statistics" from the palette and from the Details popover, with Mosquitto and
/// its shipped `sys_interval`: the broker sends `version` when the subscription starts, so the
/// test needs no 10 s tick. The second run keeps the one `$SYS/#` row. In a narrow window the
/// sheet closes with the focus on the list, and Enter opens the selected topic, not the summary.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn broker_statistics_show_from_the_palette_and_the_popover_and_the_sheet_closes_with_the_list_focus(
    cx: &mut TestAppContext,
) {
    use crate::brokerstats::{Body, SYS_FILTER};
    let (mut cx, nav) = start(cx);
    let cx = &mut cx;
    let topic = format!("bs{}", rid());
    subscribe(cx, &nav, &topic);
    publish(cx, &topic, "x", true);
    wait(cx, "the message", |cx| {
        nav.read_with(cx, |v, _| v.store.find(&topic).is_some())
    });
    click_at(cx, "view-switch", 0.75);
    draw_twice(cx);
    let at = row_center(cx, &nav, &topic);
    cx.simulate_click(at, Modifiers::none());
    draw_twice(cx);
    let state = |cx: &mut VisualTestContext| {
        nav.read_with(cx, |v, _| {
            (v.sel_topic, v.selection, v.view, v.show_only.clone())
        })
    };
    let before = state(cx);
    assert!(before.0.is_some());
    let sys_rows = |cx: &mut VisualTestContext| {
        nav.read_with(cx, |v, _| {
            v.subs
                .rows
                .iter()
                .filter(|s| &*s.filter == SYS_FILTER)
                .map(|s| (s.req, s.state.clone()))
                .collect::<Vec<_>>()
        })
    };
    assert!(sys_rows(cx).is_empty());

    // The palette.
    cx.simulate_keystrokes("secondary-k");
    cx.simulate_input("Broker: Show statistics");
    cx.simulate_keystrokes("enter");
    wait(cx, "the Version row", |cx| {
        nav.read_with(cx, |v, _| {
            matches!(v.stats_body(), Body::Rows { rows, .. }
                if rows.iter().any(|r| r.0 == "Version" && r.1.contains("mosquitto version")))
        })
    });
    draw_twice(cx);
    assert!(
        cx.debug_bounds("bstats-title").is_some(),
        "no summary header"
    );
    assert!(
        cx.debug_bounds("bstats-Version").is_some(),
        "no Version row"
    );
    let rows = sys_rows(cx);
    assert_eq!(rows.len(), 1);
    assert!(matches!(rows[0].1, SubState::Active(_) | SubState::Pending));
    assert_eq!(
        state(cx),
        before,
        "the action changed the selection or the view"
    );
    let req = rows[0].0;

    // The popover, a second run: the same row.
    click(cx, "close-details");
    draw_twice(cx);
    assert!(!nav.read_with(cx, |v, _| v.stats_open || v.details_open));
    click(cx, "status-details-button");
    cx.run_until_parked();
    draw_twice(cx);
    click(cx, "show-broker-stats");
    cx.run_until_parked();
    draw_twice(cx);
    assert!(nav.read_with(cx, |v, _| v.stats_open && v.details_open));
    let rows = sys_rows(cx);
    assert_eq!(rows.len(), 1, "a second $SYS/# row");
    assert_eq!(rows[0].0, req, "a new request for the same row");
    assert_eq!(state(cx), before);

    // A narrow window: select the topic, open the summary, close the sheet.
    click(cx, "close-details");
    cx.simulate_resize(size(px(800.), px(600.)));
    draw_twice(cx);
    let at = row_center(cx, &nav, &topic);
    cx.simulate_click(at, Modifiers::none());
    draw_twice(cx);
    cx.run_until_parked();
    assert!(
        nav.read_with(cx, |v, _| v.sheet_open),
        "no sheet for the topic"
    );
    cx.simulate_keystrokes("escape");
    settle_dialog(cx);
    assert!(!nav.read_with(cx, |v, _| v.sheet_open));
    cx.simulate_keystrokes("secondary-k");
    cx.simulate_input("Broker: Show statistics");
    cx.simulate_keystrokes("enter");
    settle_dialog(cx);
    assert!(
        nav.read_with(cx, |v, _| v.sheet_open && v.stats_open),
        "no summary sheet"
    );
    cx.simulate_keystrokes("escape");
    settle_dialog(cx);
    let list = nav.read_with(cx, |v, _| v.list_focus.clone());
    assert!(!nav.read_with(cx, |v, _| v.sheet_open || v.stats_open));
    assert!(
        cx.update(|w, _| list.is_focused(w)),
        "the list has no focus"
    );
    cx.simulate_keystrokes("enter");
    settle_dialog(cx);
    assert!(nav.read_with(cx, |v, _| v.sheet_open && !v.stats_open));
    assert_eq!(
        nav.read_with(cx, |v, _| v.selected_topic().map(|t| t.0)),
        Some(topic.clone()),
        "Enter did not open the selected topic"
    );
    assert_eq!(sys_rows(cx).len(), 1);

    // The summary in the wide pane, then a narrow window: Enter opens the selected topic.
    cx.simulate_keystrokes("escape");
    settle_dialog(cx);
    cx.simulate_resize(size(px(1400.), px(900.)));
    draw_twice(cx);
    cx.simulate_keystrokes("secondary-k");
    cx.simulate_input("Broker: Show statistics");
    cx.simulate_keystrokes("enter");
    settle_dialog(cx);
    assert!(nav.read_with(cx, |v, _| v.stats_open && v.details_open));
    cx.simulate_resize(size(px(800.), px(600.)));
    draw_twice(cx);
    cx.update(|w, cx| list.focus(w, cx));
    cx.simulate_keystrokes("enter");
    settle_dialog(cx);
    assert!(
        nav.read_with(cx, |v, _| v.sheet_open && !v.stats_open),
        "Enter opened the summary, not the selected topic"
    );
}

/// The broker summary draws again for a second value of `uptime`, not only for the first
/// `version`. It needs no broker.
#[gpui_kit::test]
fn the_broker_summary_draws_again_for_a_new_uptime(cx: &mut TestAppContext) {
    use crate::brokerstats::Body;
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    let uptime = |cx: &mut VisualTestContext| {
        nav.read_with(cx, |v, _| match v.stats_body() {
            Body::Rows { rows, .. } => rows
                .into_iter()
                .find(|r| r.0 == "Uptime")
                .map(|r| r.1)
                .unwrap_or_default(),
            other => format!("{other:?}"),
        })
    };
    insert_msg(cx, &nav, "$SYS/broker/version", "mosquitto version 2.1.2");
    insert_msg(cx, &nav, "$SYS/broker/uptime", "45 seconds");
    nav.update(cx, |v, cx| {
        v.subs.push(
            crate::brokerstats::SYS_FILTER,
            navigator_core::Qos::AtMostOnce,
        );
        v.stats_open = true;
        v.details_open = true;
        cx.notify();
    });
    draw_twice(cx);
    assert_eq!(uptime(cx), "45 s");
    let before = pane_renders(cx, &nav);
    insert_msg(cx, &nav, "$SYS/broker/uptime", "55 seconds");
    draw_twice(cx);
    assert_eq!(uptime(cx), "55 s");
    assert!(
        pane_renders(cx, &nav) > before,
        "the summary did not draw for the new uptime"
    );
    // A message for another topic does not draw it.
    let before = pane_renders(cx, &nav);
    insert_msg(cx, &nav, "t/other", "zz");
    draw_twice(cx);
    assert_eq!(pane_renders(cx, &nav), before);
    // The row goes away: the summary ends and the pane shows the selection again.
    nav.update(cx, |v, cx| {
        v.subs.remove(crate::brokerstats::SYS_FILTER);
        cx.notify();
    });
    draw_twice(cx);
    assert!(!nav.read_with(cx, |v, _| v.stats_open));
}

/// The summary ends when the `$SYS/#` row goes with a new subscription list that is not dirty
/// (a profile switch or a reconnect), and when a wider window closes the sheet. No broker.
#[gpui_kit::test]
fn the_broker_summary_ends_with_its_row_and_with_the_sheet(cx: &mut TestAppContext) {
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    let open_stats = |cx: &mut VisualTestContext| {
        nav.update(cx, |v, cx| {
            v.subs.push(
                crate::brokerstats::SYS_FILTER,
                navigator_core::Qos::AtMostOnce,
            );
            v.stats_open = true;
            v.details_open = true;
            cx.notify();
        });
        draw_twice(cx);
        assert!(nav.read_with(cx, |v, _| v.stats_open));
    };
    open_stats(cx);
    nav.update(cx, |v, cx| {
        v.subs = Default::default();
        cx.notify();
    });
    draw_twice(cx);
    assert!(
        !nav.read_with(cx, |v, _| v.stats_open),
        "the old values stay"
    );
    // A narrow window: the sheet shows the summary. A wider window closes the sheet and the
    // summary.
    cx.simulate_resize(size(px(800.), px(600.)));
    draw_twice(cx);
    nav.update(cx, |v, cx| {
        v.subs.push(
            crate::brokerstats::SYS_FILTER,
            navigator_core::Qos::AtMostOnce,
        );
        v.stats_open = true;
        cx.notify();
    });
    cx.update(|w, cx| nav.update(cx, |v, cx| v.open_details_sheet(w, cx)));
    draw_twice(cx);
    assert!(nav.read_with(cx, |v, _| v.sheet_open && v.stats_open));
    cx.simulate_resize(size(px(1400.), px(900.)));
    draw_twice(cx);
    settle_dialog(cx);
    assert!(nav.read_with(cx, |v, _| !v.sheet_open && !v.stats_open));
}

/// A selection that changes while the window is too narrow for the pane: the pane has it in the
/// frame where a wider window shows it again. It needs no broker.
#[gpui_kit::test]
fn the_pane_has_the_new_selection_when_the_window_grows(cx: &mut TestAppContext) {
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    cx.simulate_resize(size(px(1500.), px(900.)));
    insert_msg(cx, &nav, "t/a", "aa");
    insert_msg(cx, &nav, "t/b", "bb");
    draw_twice(cx);
    wait(cx, "the text of A", |cx| {
        nav.read_with(cx, |v, cx| v.pane.read(cx).insp.full == "aa")
    });
    cx.simulate_resize(size(px(500.), px(900.)));
    draw_twice(cx);
    nav.update(cx, |v, cx| {
        let id = v.store.find("t/b").expect("t/b");
        v.select(id, v.gate.generation(), v.store.epoch(), false, cx);
    });
    draw_twice(cx);
    let before = nav.read_with(cx, |v, cx| v.pane.read(cx).drawn_topics.len());
    cx.simulate_resize(size(px(1500.), px(900.)));
    draw_twice(cx);
    let drawn = nav.read_with(cx, |v, cx| v.pane.read(cx).drawn_topics[before..].to_vec());
    assert!(!drawn.is_empty());
    assert!(
        drawn.iter().all(|t| t == "t/b"),
        "the pane drew the old selection: {drawn:?}"
    );
    wait(cx, "the text of B", |cx| {
        nav.read_with(cx, |v, cx| v.pane.read(cx).insp.full == "bb")
    });
}

fn composer_renders(cx: &mut VisualTestContext, nav: &Entity<Navigator>) -> usize {
    nav.read_with(cx, |v, cx| v.comp.read(cx).renders)
}

/// The composer is its own view: a flood that it does not show does not draw it. Each input that
/// it shows does. It needs no broker.
#[gpui_kit::test]
fn the_composer_draws_for_its_inputs_and_not_for_a_flood(cx: &mut TestAppContext) {
    use crate::composer::Draft;
    use navigator_core::net::Protocol;
    use navigator_core::settings::ThemeMode;
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    cx.update(|w, _| w.activate_window());
    cx.simulate_keystrokes("secondary-shift-n");
    // The first message selects its row: the list changes once.
    insert_msg(cx, &nav, "t/first", "zz");
    draw_twice(cx);
    draw_twice(cx);
    let before = composer_renders(cx, &nav);
    assert!(before > 0);
    for i in 0..30 {
        insert_msg(cx, &nav, &format!("t/flood/{i}"), "zz");
        draw_twice(cx);
    }
    assert_eq!(
        composer_renders(cx, &nav),
        before,
        "the composer drew for a flood"
    );
    // Each change must draw the composer in the next frame: the count grows.
    let mut seen = before;
    let mut grows =
        |cx: &mut VisualTestContext, what: &str, change: &mut dyn FnMut(&mut VisualTestContext)| {
            change(cx);
            // The pane has the new inputs before any frame (a test app can draw while the
            // change flushes, so the count alone would not show a late update).
            let (shown, result, connected, v5) = nav.read_with(cx, |v, c| {
                let result = v
                    .last_result
                    .as_ref()
                    .map_or(String::new(), |(_, t)| t.clone());
                let shown = v.comp.read(c).inputs.clone();
                (
                    shown,
                    result,
                    v.connected(),
                    v.composer_protocol() == Protocol::V5,
                )
            });
            assert_eq!(
                (shown.result, shown.connected, shown.v5),
                (result, connected, v5),
                "the composer got an old input for {what}"
            );
            // One frame: the change shows at once, not one frame later.
            cx.update(|w, cx| {
                w.draw(cx).clear(cx);
            });
            let now = composer_renders(cx, &nav);
            assert!(now > seen, "the composer did not draw for {what}");
            seen = now;
        };
    grows(cx, "an edit", &mut |cx| cx.simulate_input("a"));
    grows(cx, "a result", &mut |cx| {
        nav.update(cx, |v, cx| {
            v.last_result = Some((1, "Sent".into()));
            cx.notify();
        })
    });
    grows(cx, "a connection", &mut |cx| {
        nav.update(cx, |v, cx| {
            v.status.state = ConnState::Connected;
            cx.notify();
        })
    });
    grows(cx, "a protocol", &mut |cx| {
        nav.update(cx, |v, cx| {
            v.settings.profiles[0].protocol = Protocol::V5;
            v.profile = v.settings.profiles.first().cloned();
            cx.notify();
        })
    });
    grows(cx, "a fill", &mut |cx| {
        let d = Draft {
            topic: "t/fill".into(),
            ..Draft::default()
        };
        cx.update(|w, cx| {
            nav.update(cx, |v, cx| {
                v.comp
                    .update(cx, |c, cx| c.replace_composer(d, true, w, cx))
            })
        })
    });
    grows(cx, "a theme", &mut |cx| {
        let dark = nav.read_with(cx, |v, _| v.settings.ui.theme_mode == ThemeMode::Dark);
        let to = if dark {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };
        cx.update(|w, cx| nav.update(cx, |v, cx| v.set_appearance(to, w, cx)))
    });
    grows(cx, "a resize", &mut |cx| {
        cx.simulate_resize(size(px(1300.), px(800.)))
    });
}

/// A selected message row that the store removes: the pane says so. It needs no broker.
#[gpui_kit::test]
fn the_pane_shows_that_the_selected_row_was_removed(cx: &mut TestAppContext) {
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    insert_msg(cx, &nav, "t/row", "aa");
    nav.update(cx, |v, cx| {
        let id = match v.store.list_row(0) {
            Some(RowView::Message { id, .. }) => id,
            _ => panic!("no row"),
        };
        v.select_row(id, cx);
    });
    draw_twice(cx);
    assert!(cx.debug_bounds("evicted-note").is_none());
    nav.update(cx, |v, cx| {
        v.store.clear();
        cx.notify();
    });
    draw_twice(cx);
    assert!(
        cx.debug_bounds("evicted-note").is_some(),
        "the pane keeps its last frame after the eviction"
    );
}

/// Clear on a live connection, with a real broker. A message that waits in the net queue when
/// the user clears is dropped, and its queue credit comes back. The subscription, the pause and
/// the next messages stay. The button asks first, and Enter chooses Clear.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn clear_drops_what_came_before_it_and_keeps_the_rest(cx: &mut TestAppContext) {
    use navigator_core::net::{Command, Outgoing};
    use navigator_core::store::DirectionFilter;
    use navigator_core::{MsgProps, Qos};
    let (mut cx, nav) = start(cx);
    let cx = &mut cx;
    let topic = format!("clear/{}", rid());
    subscribe(cx, &nav, &topic);
    publish(cx, &topic, "before", true);
    wait(cx, "the first message", |cx| received(cx, &nav).len() == 1);

    // A message that waits in the net queue: the test runs no task, so the merge cannot take it.
    nav.update(cx, |v, _| {
        let old = Outgoing {
            op_id: u64::MAX,
            topic: topic.clone(),
            payload: "old".into(),
            qos: Qos::AtMostOnce,
            retain: false,
            props: MsgProps::default(),
        };
        v.net.send(Command::Publish(Box::new(old))).expect("send");
    });
    let end = Instant::now() + Duration::from_secs(10);
    while nav.read_with(cx, |v, _| v.net.queued_msgs()) == 0 {
        assert!(Instant::now() < end, "the message did not reach the queue");
        std::thread::sleep(Duration::from_millis(5));
    }
    let epoch = nav.update(cx, |v, cx| {
        v.toggle_pause(cx);
        let epoch = v.store.epoch();
        v.set_direction(DirectionFilter::Received, cx);
        v.clear_messages(true, cx);
        assert!(
            v.direction == DirectionFilter::Received,
            "Clear keeps the filters"
        );
        assert!(v.store.is_paused(), "Clear keeps the pause");
        assert_eq!((v.store.list_len(), v.store.stats().topics), (0, 0));
        epoch
    });
    wait(cx, "the queue to drain", |cx| {
        nav.read_with(cx, |v, _| {
            v.net.queued_msgs() == 0 && v.net.queued_bytes() == 0
        })
    });
    nav.update(cx, |v, _| {
        assert!(v.store.epoch() > epoch);
        assert_eq!(v.store.stats().messages, 0, "the old message was stored");
        assert!(v.store.is_paused() && v.store.rows().is_empty() && !v.can_clear());
        assert!(
            v.subs
                .rows
                .iter()
                .any(|s| matches!(s.state, SubState::Active(_)))
        );
    });

    // The pause ends: only the messages after Clear show.
    nav.update(cx, |v, cx| v.toggle_pause(cx));
    publish(cx, &topic, "after", false);
    wait(cx, "the message after Clear", |cx| {
        received(cx, &nav).len() == 1
    });
    assert_eq!(received(cx, &nav), [(topic.clone(), "after".to_owned())]);
    // The filter "Received" stays: the Sent row of the same publish is hidden.
    assert_eq!(nav.read_with(cx, |v, _| rows(v)).len(), 1);

    // A message above the Clear boundary that waits in the net queue keeps the tick of its
    // receive time. The test runs no task while it waits, so the merge comes 3 ticks later.
    let sent = navigator_core::tick::now_tick();
    nav.update(cx, |v, _| {
        let late = Outgoing {
            op_id: u64::MAX - 1,
            topic: topic.clone(),
            payload: "late".into(),
            qos: Qos::AtMostOnce,
            retain: false,
            props: MsgProps::default(),
        };
        v.net.send(Command::Publish(Box::new(late))).expect("send");
    });
    let end = Instant::now() + Duration::from_secs(10);
    while nav.read_with(cx, |v, _| v.net.queued_msgs()) == 0 {
        assert!(Instant::now() < end, "the message did not reach the queue");
        std::thread::sleep(Duration::from_millis(5));
    }
    let queued = navigator_core::tick::now_tick();
    std::thread::sleep(Duration::from_millis(900));
    wait(cx, "the late message", |cx| received(cx, &nav).len() == 2);
    let fresh = nav.read_with(cx, |v, _| {
        v.store
            .get(v.store.find(&topic).expect("topic"))
            .expect("view")
            .fresh
    });
    assert!(
        (sent..=queued).contains(&fresh) && fresh + 3 <= navigator_core::tick::now_tick(),
        "the tick {fresh} is not the receive tick ({sent}..={queued})"
    );

    // The button asks first. Escape keeps the rows, and also Enter: the focus is on Cancel.
    for key in ["escape", "enter"] {
        choose_clear_local(cx);
        press(cx, key);
        settle_dialog(cx);
        assert!(
            cx.debug_bounds("message-actions").is_some()
                && !cx.update(gpui_kit::component::WindowExt::has_active_dialog),
            "{key} did not close the question"
        );
        assert!(nav.read_with(cx, |v, _| v.can_clear()), "{key} cleared");
    }
    choose_clear_local(cx);
    confirm_question(cx);
    wait(cx, "Clear", |cx| nav.read_with(cx, |v, _| !v.can_clear()));
}

/// Clear needs no connection for these. A late result of a cleared row is ignored, and the
/// acknowledgement of our own retained publish still sets the retained state of the topic. A
/// tree click that was drawn before Clear does nothing. The drops on screen start again at 0,
/// and a drop alone enables Clear. A "Reconnected" event from before Clear adds no marker.
#[gpui_kit::test]
fn clear_keeps_the_broker_state_and_ignores_what_came_before_it(cx: &mut TestAppContext) {
    use navigator_core::net::{Event, Protocol, PublishResult};
    use navigator_core::store::{Insert, SendStatus};
    use navigator_core::{Incoming, MsgProps, Qos};
    use std::sync::atomic::Ordering;

    use crate::messages::status_text;
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    nav.update(cx, |v, cx| {
        // Two sent rows: a retained QoS 1 publish and a plain one.
        for (op, topic, retain) in [(1, "kept/topic", true), (2, "plain/topic", false)] {
            v.store.record_sent(
                op,
                topic,
                "x".into(),
                Qos::AtLeastOnce,
                retain,
                MsgProps::default(),
                std::time::SystemTime::now(),
                Protocol::V5,
            );
        }
        let msg = |topic: &str| Incoming {
            generation: 0,
            topic: topic.into(),
            payload: "v".into(),
            qos: Qos::AtMostOnce,
            retain: false,
            props: MsgProps::default(),
            received_at: std::time::SystemTime::UNIX_EPOCH,
            protocol: Protocol::V5,
            seq: 0,
            fresh_tick: 0,
        };
        let Insert::Stored(old) = v.store.insert(msg("a/b")) else {
            panic!("not stored");
        };
        let epoch = v.store.epoch();
        v.last_result = Some((1, status_text(&SendStatus::Sending)));
        v.clear_messages(true, cx);
        assert_eq!(v.store.stats().list_rows, 0);
        assert!(
            v.last_result.is_some(),
            "the composer keeps its result line"
        );
        let Insert::Stored(new) = v.store.insert(msg("a/b")) else {
            panic!("not stored");
        };
        // The old tree row names the same slot, but its click is from the old store.
        assert_eq!(old, new);
        assert!(!v.select(old, v.gate.generation(), epoch, false, cx));
        assert!(v.sel_topic.is_none());
        assert!(v.select(new, v.gate.generation(), v.store.epoch(), false, cx));

        for op_id in [1, 2] {
            v.on_event(
                Event::Published {
                    generation: 0,
                    op_id,
                    result: PublishResult::Acknowledged,
                },
                cx,
            );
        }
        assert!(v.store.has_retained_topic("kept/topic"));
        assert!(!v.store.has_retained_topic("plain/topic"));
        assert_eq!(v.store.stats().list_rows, 1, "a late result adds no row");
        assert_eq!(
            v.last_result,
            Some((1, status_text(&SendStatus::Acknowledged)))
        );

        // Drops: the net counter is not reset, so the screen shows the difference.
        v.clear_messages(true, cx);
        assert_eq!((v.shown_drops(), v.can_clear()), (0, false));
        v.net.stats.drops.fetch_add(2, Ordering::Relaxed);
        assert_eq!((v.shown_drops(), v.can_clear()), (2, true));
        v.clear_messages(true, cx);
        assert_eq!((v.shown_drops(), v.can_clear()), (0, false));

        // A "Reconnected" event that the net thread made before Clear adds no marker. One after
        // it does.
        let boundary = v.clear_seq;
        let (before, after) = (std::time::UNIX_EPOCH, std::time::SystemTime::now());
        for (at, seq) in [(before, boundary), (after, boundary + 1)] {
            v.on_event(
                Event::Reconnected {
                    generation: 0,
                    at,
                    seq,
                },
                cx,
            );
        }
        assert_eq!(v.store.stats().list_rows, 1);
        assert!(
            matches!(v.store.list_row(0), Some(RowView::Reconnected { at, .. }) if at == after)
        );
    });
}

/// Types a topic and a payload in the composer, without a Publish.
fn fill_composer(cx: &mut VisualTestContext, topic: &str, text: &str) {
    cx.simulate_keystrokes("secondary-shift-n");
    cx.simulate_keystrokes("secondary-a");
    cx.simulate_input(topic);
    cx.simulate_keystrokes("tab secondary-a");
    cx.simulate_input(text);
}

/// Schedule dialog to job to Scheduled row to Remove, with the window only. It needs no broker:
/// a job that starts offline waits.
#[gpui_kit::test]
fn the_schedule_dialog_starts_a_job_that_shows_as_a_row_and_remove_all_ends_it(
    cx: &mut TestAppContext,
) {
    use crate::schedule::State;
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    // The details pane is open: the frame check of a lost focus must also run then.
    insert_msg(cx, &nav, "sched/other", "1");
    draw_twice(cx);
    assert!(nav.read_with(cx, |v, _| v.details_open && !v.narrow));
    // No job: no section, no status bar button, and no task.
    assert!(cx.debug_bounds("scheduled-status").is_none());
    fill_composer(cx, "sched/gui", r#"{"a":1}"#);
    // The control that has the focus now: the dialog gives it back after Start and after Cancel.
    let before = cx
        .update(|w, cx| w.focused(cx))
        .expect("a control has the focus");
    cx.simulate_keystrokes("secondary-k");
    cx.simulate_input("Publish: Schedule");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    // The header counts the live draft: a Beautify that ends while the dialog is open changes it.
    draw_twice(cx);
    assert!(
        cx.debug_bounds("schedule-summary sched/gui · QoS 0 · 7 B")
            .is_some()
    );
    let comp = nav.read_with(cx, |v, _| v.comp.clone());
    cx.update(|w, cx| comp.update(cx, |c, cx| c.format_json(true, w, cx)));
    cx.run_until_parked();
    draw_twice(cx);
    assert!(
        cx.debug_bounds("schedule-summary sched/gui · QoS 0 · 12 B")
            .is_some(),
        "the header keeps the size from before the Beautify"
    );
    // Three Tabs from the interval reach Cancel (the switch is off while offline). Enter on Cancel presses Cancel:
    // it does not start the job. (The dialog opens again for the rest of the test.)
    cx.simulate_keystrokes("tab tab tab");
    press(cx, "enter");
    settle_dialog(cx);
    assert!(
        cx.debug_bounds("schedule-start").is_none(),
        "Cancel did not close"
    );
    assert!(nav.read_with(cx, |v, _| v.sched.jobs.list.is_empty()));
    cx.simulate_keystrokes("secondary-k");
    cx.simulate_input("Publish: Schedule");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    draw_twice(cx);
    // Enter on the ✕ of the header (the 5th Tab offline) is the dialog's Confirm: it closes the
    // dialog and never starts the job.
    cx.simulate_keystrokes("tab tab tab tab tab");
    press(cx, "enter");
    settle_dialog(cx);
    assert!(nav.read_with(cx, |v, _| v.sched.jobs.list.is_empty()));
    assert!(
        cx.debug_bounds("schedule-start").is_none(),
        "Enter on the ✕ did not close the dialog"
    );
    cx.simulate_keystrokes("secondary-k");
    cx.simulate_input("Publish: Schedule");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    draw_twice(cx);
    // The dialog focuses the interval, not the tabs: Select all and the digit go to the input.
    // 0 s is under the minimum: Enter keeps the dialog open and starts nothing.
    cx.simulate_keystrokes("secondary-a");
    cx.simulate_input("0");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(nav.read_with(cx, |v, _| v.sched.jobs.list.is_empty()));
    assert!(
        cx.debug_bounds("schedule-start").is_some(),
        "the dialog closed"
    );
    cx.simulate_keystrokes("secondary-a");
    cx.simulate_input("5");
    click(cx, "schedule-start");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("schedule-start").is_none(),
        "the dialog stays"
    );
    nav.read_with(cx, |v, _| {
        let jobs = &v.sched.jobs.list;
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].out.topic, "sched/gui");
        assert_eq!(jobs[0].draft.payload, "{\n  \"a\": 1\n}");
        assert_eq!(jobs[0].schedule.every(), Some(Duration::from_secs(5)));
        // Offline: the job waits, and no task runs for it.
        assert_eq!(jobs[0].state, State::Waiting);
        assert!(v.sched.jobs.next_wake().is_none());
    });
    // Start gives the focus back, and the fallback of the root does not take it.
    settle_dialog(cx);
    assert!(
        cx.update(|w, _| before.is_focused(w)),
        "the composer has no focus after Start"
    );
    draw_twice(cx);
    assert!(
        cx.debug_bounds("job-1").is_some(),
        "no row in the Scheduled section"
    );
    assert!(
        cx.debug_bounds("scheduled-status").is_some(),
        "no status bar button"
    );
    // Change schedule opens on the interval, and Esc gives the focus back too.
    cx.update(|w, cx| nav.update(cx, |v, cx| v.sched_open_change(1, w, cx)));
    cx.run_until_parked();
    draw_twice(cx);
    assert!(cx.debug_bounds("schedule-start").is_some(), "no dialog");
    cx.simulate_keystrokes("secondary-a");
    cx.simulate_input("9");
    cx.simulate_keystrokes("escape");
    settle_dialog(cx);
    assert!(
        cx.debug_bounds("schedule-start").is_none(),
        "Esc did not close"
    );
    assert!(
        cx.update(|w, _| before.is_focused(w)),
        "the composer has no focus after Cancel"
    );
    nav.read_with(cx, |v, _| {
        let every = v.sched.jobs.list[0].schedule.every();
        assert_eq!(every, Some(Duration::from_secs(5)), "Esc saved a change");
    });
    // The same from the `⋯` menu of the row: the menu is gone when the dialog opens, so the
    // dialog gives the focus back to the Scheduled section, and not to the root.
    click(cx, "job-menu-1");
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_keystrokes("down down down down enter");
    cx.run_until_parked();
    draw_twice(cx);
    assert!(
        cx.debug_bounds("schedule-start").is_some(),
        "the menu did not open Change schedule"
    );
    cx.simulate_keystrokes("escape");
    settle_dialog(cx);
    let section = nav.read_with(cx, |v, _| v.sched.focus.clone());
    assert!(
        cx.update(|w, _| section.is_focused(w)),
        "the Scheduled section has no focus after Cancel from the row menu"
    );
    click(cx, "scheduled-status");

    cx.simulate_keystrokes("secondary-k");
    cx.simulate_input("Schedule: Remove all");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    draw_twice(cx);
    confirm_question(cx);
    cx.run_until_parked();
    draw_twice(cx);
    nav.read_with(cx, |v, _| {
        assert!(v.sched.jobs.list.is_empty());
        assert!(
            v.sched.task.is_none(),
            "a scheduler task runs without a job"
        );
    });
    assert!(cx.debug_bounds("job-1").is_none());
    assert!(cx.debug_bounds("scheduled-status").is_none());
    // The Scheduled section had the focus and is gone: the root takes it (not a handle that is
    // not in the frame).
    settle_dialog(cx);
    let root = nav.read_with(cx, |v, _| v.root_focus.clone());
    assert!(
        cx.update(|w, _| root.is_focused(w)),
        "the focus is on a section that is gone"
    );
}

/// One job at the fastest interval against Mosquitto: every tick is a Sent row with a result, the
/// gap is about 100 ms, a disconnect makes the job wait (nothing is sent or queued), a reconnect
/// continues it, "Stop after" 3 stops at exactly 3, and with no job left no task runs.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn a_scheduled_job_publishes_at_its_interval_waits_through_a_reconnect_and_stops_after_n(
    cx: &mut TestAppContext,
) {
    use crate::composer::Draft;
    use crate::schedule::State;
    use navigator_core::Qos;
    use navigator_core::store::SendStatus;
    // MQTT 5: the broker window comes from the CONNACK (Mosquitto: Receive Maximum 20).
    let (mut cx, nav) = start_on(cx, 18830, true);
    let cx = &mut cx;
    let topic = format!("sched/{}", rid());
    let draft = |topic: &str, qos| Draft {
        topic: topic.into(),
        payload: "tick".into(),
        qos,
        ..Draft::default()
    };
    // The send times and the results of the Sent rows of a topic.
    let sent = |cx: &mut VisualTestContext, topic: &str| -> Vec<(std::time::SystemTime, bool)> {
        nav.read_with(cx, |v, _| {
            let mut out: Vec<_> = (0..v.store.list_len())
                .filter_map(|i| match v.store.list_row(i)? {
                    RowView::Message {
                        topic: t,
                        msg,
                        direction: Direction::Sent,
                        status,
                        ..
                    } if t == topic => Some((
                        msg.received_at,
                        matches!(status, Some(SendStatus::Sent | SendStatus::Acknowledged)),
                    )),
                    _ => None,
                })
                .collect();
            out.sort();
            out
        })
    };
    subscribe(cx, &nav, &topic);
    // "Options…" in the `⋯` menu of the subscription row (MQTT 5): the menu closes first, and
    // Esc gives the focus back to the list, not to the root.
    draw_twice(cx);
    click(cx, sub_row_menu(&topic));
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_keystrokes("end up enter");
    cx.run_until_parked();
    draw_twice(cx);
    assert!(
        cx.update(|w, cx| w.has_active_dialog(cx)),
        "the menu did not open the options"
    );
    cx.simulate_keystrokes("escape");
    settle_dialog(cx);
    let list = nav.read_with(cx, |v, _| v.subs_focus.clone());
    assert!(
        cx.update(|w, _| list.is_focused(w)),
        "the subscription list has no focus after Esc"
    );
    // Enter on the "Publish once now" switch (enabled while connected) presses the switch. It does
    // not submit the dialog: no job starts, and the dialog stays open. Enter in the "Stop after"
    // input still submits.
    fill_composer(cx, &format!("{topic}/sw"), "x");
    cx.simulate_keystrokes("secondary-k");
    cx.simulate_input("Publish: Schedule");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_keystrokes("tab tab tab");
    press(cx, "enter");
    draw_twice(cx);
    assert!(
        cx.debug_bounds("schedule-start").is_some(),
        "Enter on the switch closed the dialog"
    );
    assert!(nav.read_with(cx, |v, _| v.sched.jobs.list.is_empty()));
    cx.simulate_keystrokes("shift-tab");
    cx.simulate_input("3");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        nav.read_with(cx, |v, _| v.sched.jobs.list.len()),
        1,
        "Enter in Stop after did not submit"
    );
    nav.update(cx, |v, cx| v.sched_clear(cx));
    settle_dialog(cx);
    let id = nav
        .update(cx, |v, cx| {
            v.sched_start(
                draft(&topic, Qos::AtMostOnce),
                crate::schedule::Schedule::Every(Duration::from_millis(100)),
                None,
                false,
                cx,
            )
        })
        .expect("start");
    wait(cx, "20 ticks", |cx| sent(cx, &topic).len() >= 20);
    let rows = sent(cx, &topic);
    let gap = rows
        .last()
        .expect("rows")
        .0
        .duration_since(rows[0].0)
        .expect("time order")
        / (rows.len() as u32 - 1);
    assert!(
        gap > Duration::from_millis(90) && gap < Duration::from_millis(130),
        "the mean gap is {gap:?}"
    );
    // Every row but the newest has its result.
    assert!(
        rows[..rows.len() - 1].iter().all(|r| r.1),
        "a row has no result: {rows:?}"
    );
    nav.read_with(cx, |v, _| {
        let j = v.sched.jobs.get(id).expect("job");
        assert_eq!(j.state, State::Running);
        assert_eq!((j.counts.rejected, j.counts.unknown), (0, 0));
    });

    // A disconnect: the job waits and nothing goes out.
    click(cx, "connect");
    wait(cx, "disconnect", |cx| {
        nav.read_with(cx, |v, _| v.status.state == ConnState::Disconnected)
    });
    nav.read_with(cx, |v, _| {
        assert_eq!(v.sched.jobs.get(id).expect("job").state, State::Waiting);
        assert!(
            v.sched.jobs.next_wake().is_none(),
            "a task waits for a Waiting job"
        );
    });
    let offline = sent(cx, &topic).len();
    pass_time(cx, Duration::from_millis(600));
    assert_eq!(
        sent(cx, &topic).len(),
        offline,
        "a job published while offline"
    );
    // The reconnect continues the job.
    click(cx, "connect");
    wait(cx, "more ticks", |cx| sent(cx, &topic).len() >= offline + 5);
    assert_eq!(
        nav.read_with(cx, |v, _| v.sched.jobs.get(id).expect("job").state.clone()),
        State::Running
    );

    // "Stop after" 3 stops at exactly 3.
    let limited = format!("{topic}/n");
    let n_id = nav
        .update(cx, |v, cx| {
            v.sched_start(
                draft(&limited, Qos::AtLeastOnce),
                crate::schedule::Schedule::Every(Duration::from_millis(100)),
                Some(3),
                false,
                cx,
            )
        })
        .expect("start");
    wait(cx, "Finished", |cx| {
        nav.read_with(cx, |v, _| {
            v.sched.jobs.get(n_id).expect("job").state == State::Finished
        })
    });
    pass_time(cx, Duration::from_millis(400));
    assert_eq!(sent(cx, &limited).len(), 3);
    assert_eq!(
        nav.read_with(cx, |v, _| v.sched.jobs.get(n_id).expect("job").counts.sent),
        3
    );

    // The QoS 1 cap of the jobs follows the Receive Maximum of the broker: min(4, 20 / 2).
    assert_eq!(nav.read_with(cx, |v, _| v.sched.jobs.qos1_cap), 4);
    // The count-redraw timer of the Scheduled section: the running job pokes it at every tick.
    // Removing all jobs while it waits makes it do nothing when it ends (no redraw, no `last_ui`).
    wait(cx, "an armed redraw timer", |cx| {
        nav.read_with(cx, |v, _| v.sched.poke_due)
    });
    let redraws = std::rc::Rc::new(std::cell::Cell::new(0));
    let _watch = nav.update(cx, |v, cx| {
        let n = redraws.clone();
        cx.observe(&v.sched_view, move |_, _, _| n.set(n.get() + 1))
    });
    nav.update(cx, |v, cx| v.sched_clear(cx));
    // With no job left, no task runs.
    nav.read_with(cx, |v, _| {
        assert!(v.sched.task.is_none() && v.sched.jobs.next_wake().is_none());
    });
    draw_twice(cx);
    let (last_ui, drawn) = (nav.read_with(cx, |v, _| v.sched.last_ui), redraws.get());
    // The timer waits at most one second of the test clock.
    cx.executor().advance_clock(Duration::from_millis(1200));
    cx.run_until_parked();
    nav.read_with(cx, |v, _| {
        assert!(!v.sched.poke_due, "the timer did not end");
        assert_eq!(v.sched.last_ui, last_ui, "the timer drew without a job");
    });
    assert_eq!(redraws.get(), drawn, "the timer notified without a job");
}

/// Mosquitto with Receive Maximum 2 (port 18860): the QoS 1 cap of the jobs follows it (1: half of
/// the window), ticks that find no place are skipped and counted, no job stops, and a manual
/// publish still gets its result. The unit tests of `schedule.rs` cover the cap itself, also with
/// removed and replaced jobs.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn scheduled_qos_1_publishes_keep_to_half_of_a_small_broker_window(cx: &mut TestAppContext) {
    use crate::composer::Draft;
    use navigator_core::Qos;
    let (mut cx, nav) = open_on(cx, 18860, true);
    let cx = &mut cx;
    let topic = format!("sched-rm/{}", rid());
    let start_jobs = |cx: &mut VisualTestContext, nav: &Entity<Navigator>, n: usize| {
        for i in 0..n {
            let d = Draft {
                topic: format!("{topic}/{i}"),
                payload: "x".into(),
                qos: Qos::AtLeastOnce,
                ..Draft::default()
            };
            nav.update(cx, |v, cx| {
                v.sched_start(
                    d,
                    crate::schedule::Schedule::Every(Duration::from_millis(100)),
                    None,
                    false,
                    cx,
                )
            })
            .expect("start");
        }
    };
    click(cx, "connect");
    wait(cx, "connection", |cx| {
        nav.read_with(cx, |v, _| v.status.state == ConnState::Connected)
    });
    start_jobs(cx, &nav, 8);
    // Eight jobs that are due together: the cap lets one publish go out, and the rest is skipped.
    let run = |cx: &mut VisualTestContext| pass_time(cx, Duration::from_millis(1500));
    run(cx);
    // New jobs after the old ones were removed.
    nav.update(cx, |v, cx| v.sched_clear(cx));
    start_jobs(cx, &nav, 8);
    run(cx);
    nav.read_with(cx, |v, _| {
        // The CONNACK says Receive Maximum 2: one QoS 1 publish of the jobs at a time.
        let rm = v.details.current(&v.status).and_then(|d| d.v5.as_ref());
        assert_eq!(rm.map(|d| d.receive_max), Some(2));
        assert_eq!(v.sched.jobs.qos1_cap, 1);
        let c: Vec<_> = v.sched.jobs.list.iter().map(|j| j.counts).collect();
        assert!(
            c.iter().map(|c| c.sent).sum::<u64>() > 0,
            "nothing was sent: {c:?}"
        );
        assert!(
            c.iter().map(|c| c.skipped).sum::<u64>() > 0,
            "no tick was skipped: {c:?}"
        );
        assert!(c.iter().all(|c| c.rejected == 0 && c.unknown == 0), "{c:?}");
    });
    // A manual publish still gets its result.
    publish(cx, &format!("{topic}/manual"), "m", true);
    wait(cx, "the result of the manual publish", |cx| {
        nav.read_with(cx, |v, _| {
            v.last_result
                .as_ref()
                .is_some_and(|(_, t)| t.starts_with("Sent") || t.starts_with("Acknowledged"))
        })
    });
}

/// The details sheet of a narrow window: the History tab focuses the list of the History, and an
/// empty History has no list. The focus must not stay on that handle (Escape would no longer
/// close the sheet): the pane of the sheet takes it. It needs no broker.
fn the_details_sheet_keeps_a_live_focus_when_the_history_has_no_list(
    cx: &mut VisualTestContext,
    nav: &Entity<Navigator>,
) {
    use gpui_kit::component::WindowExt as _;
    cx.simulate_resize(size(px(700.), px(900.)));
    insert_msg(cx, nav, "narrow/topic", "x");
    nav.update(cx, |v, cx| {
        v.details_open = true;
        v.want_sheet = true;
        cx.notify();
    });
    draw_twice(cx);
    cx.run_until_parked();
    assert!(
        cx.update(|w, cx| w.has_active_sheet(cx)),
        "no details sheet"
    );
    // The click on the History tab of a message with no History focuses the list handle, and the
    // list is not drawn. The Message tab does not draw it either: the same lost focus.
    let pane = nav.read_with(cx, |v, _| v.pane.clone());
    cx.update(|w, cx| {
        pane.update(cx, |p, cx| {
            p.insp.hist_focus.focus(w, cx);
            cx.notify();
        })
    });
    settle_dialog(cx);
    let live = nav.read_with(cx, |v, cx| v.pane.read(cx).insp.pane_focus.clone());
    assert!(
        cx.update(|w, _| live.is_focused(w)),
        "the focus is on a list that is not drawn"
    );
    cx.simulate_keystrokes("escape");
    settle_dialog(cx);
    assert!(
        !cx.update(|w, cx| w.has_active_sheet(cx)),
        "Escape did not close the details sheet"
    );
}

/// Answers a question dialog with its verb (Clear, Delete, Discard). The focus is on Cancel, and
/// Enter does what the focused button does.
fn confirm_question(cx: &mut VisualTestContext) {
    // A palette or a menu that opened the question must close first.
    settle_dialog(cx);
    cx.simulate_keystrokes("tab");
    press(cx, "enter");
}

/// "Clear local messages…", the first item of the header "⋯" menu.
fn choose_clear_local(cx: &mut VisualTestContext) {
    click(cx, "message-actions");
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    draw_twice(cx);
}

/// Time for a closing dialog to leave and to give the focus back, with a draw in each step.
fn settle_dialog(cx: &mut VisualTestContext) {
    for _ in 0..8 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        cx.update(|w, cx| w.draw(cx).clear(cx));
    }
}

/// Opens the Schedule dialog on the Cron tab, with a message in the composer.
fn open_cron_dialog(cx: &mut VisualTestContext, topic: &str) {
    fill_composer(cx, topic, "tick");
    cx.simulate_keystrokes("secondary-k");
    cx.simulate_input("Publish: Schedule");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    draw_twice(cx);
    // The tabs are one element: the right half is Cron.
    let b = cx.debug_bounds("schedule-kind").expect("the tabs");
    cx.simulate_click(
        gpui_kit::point(b.origin.x + b.size.width * 0.75, b.center().y),
        Modifiers::none(),
    );
    cx.run_until_parked();
    draw_twice(cx);
}

/// Puts text on the clipboard and clicks Paste.
fn paste_expression(cx: &mut VisualTestContext, text: &str) {
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.to_string()));
    click(cx, "cron-paste");
    cx.run_until_parked();
    draw_twice(cx);
}

/// Waits until the dialog shows the times of the current fields.
fn wait_for_times(cx: &mut VisualTestContext) {
    wait(cx, "the next times", |cx| {
        draw_twice(cx);
        cx.debug_bounds("cron-times true").is_some() || cx.debug_bounds("cron-never").is_some()
    });
}

/// The Cron builder in the Schedule dialog, with the window only (no broker): the fields, Paste
/// (6 fields, 5 fields, a wrong count), the revision that keeps Start off until the times of the
/// current fields come, a wrong field, a pattern that never runs, and Start.
#[gpui_kit::test]
fn the_cron_builder_checks_the_fields_and_starts_a_cron_job(cx: &mut TestAppContext) {
    use crate::schedule::{Schedule, State};
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    open_cron_dialog(cx, "cron/gui");
    for f in [
        "cron-field-0",
        "cron-field-1",
        "cron-field-2",
        "cron-field-3",
        "cron-field-4",
        "cron-field-5",
    ] {
        assert!(cx.debug_bounds(f).is_some(), "{f}");
    }
    // A new job starts with "every minute". Start waits for the preview.
    assert!(cx.debug_bounds("cron-expression 0 * * * * *").is_some());
    click(cx, "schedule-start");
    cx.run_until_parked();
    assert!(nav.read_with(cx, |v, _| v.sched.jobs.list.is_empty()));
    wait_for_times(cx);

    // The help is for the field that has the focus.
    assert!(cx.debug_bounds("cron-help-1").is_none());
    click(cx, "cron-field-1");
    draw_twice(cx);
    assert!(
        cx.debug_bounds("cron-help-1").is_some(),
        "no help for the Minute field"
    );
    cx.simulate_keystrokes("tab");
    draw_twice(cx);
    assert!(
        cx.debug_bounds("cron-help-2").is_some(),
        "no help for the Hour field"
    );

    // A paste of 5 fields sets the second to 0. The list dims at once and Start is off.
    paste_expression(cx, "*/5 * * * *");
    assert!(cx.debug_bounds("cron-expression 0 */5 * * * *").is_some());
    assert!(
        cx.debug_bounds("cron-times false").is_some(),
        "the list does not dim"
    );
    // Enter in a field is as off as the button.
    click(cx, "cron-field-0");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(nav.read_with(cx, |v, _| v.sched.jobs.list.is_empty()));
    click(cx, "schedule-start");
    cx.run_until_parked();
    assert!(nav.read_with(cx, |v, _| v.sched.jobs.list.is_empty()));
    wait_for_times(cx);
    // A wrong count changes nothing.
    paste_expression(cx, "1 2 3");
    assert!(cx.debug_bounds("cron-expression 0 */5 * * * *").is_some());

    // Both day fields set: the note about the OR rule shows, with no field in focus.
    assert!(cx.debug_bounds("cron-or-note").is_none());
    paste_expression(cx, "0 0 9 15 * MON");
    assert!(cx.debug_bounds("cron-or-note").is_some(), "no OR note");

    // A wrong field turns Start off and shows no times.
    paste_expression(cx, "0 0 0 15W20 * *");
    assert!(cx.debug_bounds("cron-expression 0 0 0 15W20 * *").is_some());
    assert!(cx.debug_bounds("cron-times true").is_none());
    click(cx, "schedule-start");
    cx.run_until_parked();
    assert!(nav.read_with(cx, |v, _| v.sched.jobs.list.is_empty()));
    // A pattern that never runs turns Start off.
    paste_expression(cx, "0 0 0 30 2 *");
    wait_for_times(cx);
    assert!(cx.debug_bounds("cron-never").is_some());
    click(cx, "schedule-start");
    cx.run_until_parked();
    assert!(nav.read_with(cx, |v, _| v.sched.jobs.list.is_empty()));

    // An alias, then Start: the job is Waiting (no connection) and shows as a row.
    paste_expression(cx, "@Weekly");
    assert!(cx.debug_bounds("cron-expression 0 0 0 * * 0").is_some());
    wait_for_times(cx);
    assert!(cx.debug_bounds("cron-times true").is_some());
    click(cx, "schedule-start");
    cx.run_until_parked();
    draw_twice(cx);
    nav.read_with(cx, |v, _| {
        let jobs = &v.sched.jobs.list;
        assert_eq!(jobs.len(), 1);
        assert!(matches!(&jobs[0].schedule, Schedule::Cron(c) if c.text == "0 0 0 * * 0"));
        assert_eq!(jobs[0].state, State::Waiting);
    });
    assert!(cx.debug_bounds("job-1").is_some());
    // Change schedule on a Cron job focuses the first field, not the "Start from" list: its help
    // shows. (The dialog of Start must be gone first: its help text is for another field.)
    settle_dialog(cx);
    assert!(cx.debug_bounds("cron-help-0").is_none());
    cx.update(|w, cx| nav.update(cx, |v, cx| v.sched_open_change(1, w, cx)));
    cx.run_until_parked();
    draw_twice(cx);
    assert!(
        cx.debug_bounds("cron-help-0").is_some(),
        "no focus in field 0"
    );
}

/// The Cron builder to a Cron job to a Scheduled row to real publishes, against Mosquitto: a
/// `* * * * * *` job publishes about once a second at a subscriber, and the row shows its next
/// time. Cron times follow the wall clock, so the test waits in real time.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
#[ignore = "local tier: waits real seconds (the shipped 1 s cron tick)"]
fn a_cron_job_every_second_publishes_about_once_a_second(cx: &mut TestAppContext) {
    use crate::schedule::State;
    let (mut cx, nav) = start_on(cx, 18830, true);
    let cx = &mut cx;
    let topic = format!("cron/{}", rid());
    subscribe(cx, &nav, &topic);
    open_cron_dialog(cx, &topic);
    paste_expression(cx, "* * * * * *");
    wait_for_times(cx);
    click(cx, "schedule-start");
    cx.run_until_parked();
    draw_twice(cx);
    assert!(cx.debug_bounds("job-1").is_some(), "no row");
    // The messages at the subscriber.
    let got = |cx: &mut VisualTestContext| -> Vec<std::time::SystemTime> {
        nav.read_with(cx, |v, _| {
            let mut t: Vec<_> = (0..v.store.list_len())
                .filter_map(|i| match v.store.list_row(i)? {
                    RowView::Message {
                        topic: t,
                        msg,
                        direction: Direction::Received,
                        ..
                    } if *t == *topic => Some(msg.received_at),
                    _ => None,
                })
                .collect();
            t.sort();
            t
        })
    };
    // 10 messages: the first 8 can come from the first answer, so a refill must have worked.
    pass_time(cx, Duration::from_millis(10_800));
    let t = got(cx);
    assert!(t.len() >= 10, "{} messages in 10.8 s", t.len());
    let gaps: Vec<Duration> = t
        .windows(2)
        .map(|w| w[1].duration_since(w[0]).expect("order"))
        .collect();
    let mean = gaps.iter().sum::<Duration>() / gaps.len() as u32;
    assert!(
        mean > Duration::from_millis(900) && mean < Duration::from_millis(1100),
        "the mean gap is {mean:?}"
    );
    // Each gap is about one second, not only the mean: a double publish and a gap pass a mean.
    assert!(
        gaps.iter()
            .all(|g| *g > Duration::from_millis(500) && *g < Duration::from_millis(1600)),
        "the gaps are {gaps:?}"
    );
    nav.read_with(cx, |v, _| {
        let j = &v.sched.jobs.list[0];
        assert_eq!(j.state, State::Running);
        assert!(j.cron_next_text().is_some(), "no next time on the row");
        assert_eq!((j.counts.rejected, j.counts.unknown), (0, 0));
    });
    nav.update(cx, |v, cx| v.sched_clear(cx));
    nav.read_with(cx, |v, _| assert!(v.sched.task.is_none()));
}

/// A closed confirm dialog gives the focus back: to "⋯" for the header menu (one dialog, then two
/// in a row), and to the list for the palette. One window. It needs no broker.
#[gpui_kit::test]
fn a_confirm_dialog_gives_the_focus_back_in_every_flow(cx: &mut TestAppContext) {
    let (mut cx, nav) = open(cx);
    a_confirm_dialog_gives_the_focus_back_to_the_menu_button(&mut cx, &nav);
    back_to_back_confirm_dialogs_give_the_focus_back_to_the_menu_button(&mut cx, &nav);
    clear_from_the_palette_gives_the_focus_back_to_the_list(&mut cx, &nav);
}

/// A confirm dialog gives the focus back to the control that had it, after its exit. The window
/// has no focus for a moment, and the root must not take it then. It needs no broker.
fn a_confirm_dialog_gives_the_focus_back_to_the_menu_button(
    cx: &mut VisualTestContext,
    nav: &Entity<Navigator>,
) {
    use gpui_kit::component::WindowExt as _;
    insert_msg(cx, nav, "a/b", "x");
    draw_twice(cx);
    let list = nav.read_with(cx, |v, _| v.list_focus.clone());
    let actions = nav.read_with(cx, |v, _| v.actions_focus.clone());
    cx.update(|w, cx| list.focus(w, cx));
    // Clear asks first. Tab and Enter choose it, and the app redraws while the dialog leaves.
    choose_clear_local(cx);
    assert!(cx.update(|w, cx| w.has_active_dialog(cx)), "no dialog");
    confirm_question(cx);
    for _ in 0..6 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        cx.update(|w, cx| w.draw(cx).clear(cx));
    }
    assert!(
        !nav.read_with(cx, |v, _| v.can_clear()),
        "Enter did not choose Clear"
    );
    assert!(
        cx.update(|w, _| actions.is_focused(w)),
        "the menu button has no focus after the dialog"
    );
}

/// Two confirm dialogs one after the other: the wait after the first close must not take the
/// focus while the second one leaves. It needs no broker.
fn back_to_back_confirm_dialogs_give_the_focus_back_to_the_menu_button(
    cx: &mut VisualTestContext,
    nav: &Entity<Navigator>,
) {
    use gpui_kit::component::WindowExt as _;
    draw_twice(cx);
    let list = nav.read_with(cx, |v, _| v.list_focus.clone());
    let actions = nav.read_with(cx, |v, _| v.actions_focus.clone());
    for round in 0..2 {
        insert_msg(cx, nav, &format!("a/{round}"), "x");
        draw_twice(cx);
        cx.update(|w, cx| list.focus(w, cx));
        choose_clear_local(cx);
        assert!(cx.update(|w, cx| w.has_active_dialog(cx)), "no dialog");
        if round == 1 {
            // The second dialog stays open past 250 ms after the first close (the restore of
            // the first one is over) and closes before the 300 ms wait of the first one ends.
            cx.executor().advance_clock(Duration::from_millis(170));
            cx.run_until_parked();
        }
        // Not `confirm_question`: its wait would change the times of this test.
        cx.simulate_keystrokes("tab");
        press(cx, "enter");
        // The app redraws while the dialog leaves, then the second dialog opens 100 ms later.
        nav.update(cx, |_, cx| cx.notify());
        cx.update(|w, cx| w.draw(cx).clear(cx));
        if round == 0 {
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
    }
    for _ in 0..8 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        cx.update(|w, cx| w.draw(cx).clear(cx));
    }
    assert!(
        cx.update(|w, _| actions.is_focused(w)),
        "the menu button has no focus after the second dialog"
    );
    assert!(
        !cx.update(|w, cx| w.has_active_dialog(cx)) && !nav.read_with(cx, |v, _| v.can_clear()),
        "Enter did not choose Clear"
    );
}

/// The command palette runs "Messages: Clear local…". The question gives the focus back to the list
/// that had it before the palette. It needs no broker.
fn clear_from_the_palette_gives_the_focus_back_to_the_list(
    cx: &mut VisualTestContext,
    nav: &Entity<Navigator>,
) {
    use gpui_kit::component::WindowExt as _;
    insert_msg(cx, nav, "a/b", "x");
    draw_twice(cx);
    let list = nav.read_with(cx, |v, _| v.list_focus.clone());
    cx.update(|w, cx| list.focus(w, cx));
    cx.simulate_keystrokes("secondary-k");
    // The palette opens fully before a person can choose an entry.
    settle_dialog(cx);
    cx.simulate_input("Messages: Clear");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    draw_twice(cx);
    assert!(cx.update(|w, cx| w.has_active_dialog(cx)), "no question");
    confirm_question(cx);
    for _ in 0..8 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        cx.update(|w, cx| w.draw(cx).clear(cx));
    }
    assert!(
        !nav.read_with(cx, |v, _| v.can_clear()),
        "Enter did not choose Clear"
    );
    assert!(
        cx.update(|w, _| list.is_focused(w)),
        "the list has no focus after the question"
    );
}

/// One fade timer. A new deadline replaces the task, the same deadline keeps it, and a dropped
/// task never wakes the view. It needs no broker.
#[gpui_kit::test]
fn the_fade_timer_replaces_keeps_and_drops_its_task(cx: &mut TestAppContext) {
    use std::cell::Cell;
    use std::rc::Rc;
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    cx.run_until_parked();
    let wakes = Rc::new(Cell::new(0u32));
    let w = wakes.clone();
    let _sub = cx.update(|_, cx| cx.observe(&nav, move |_, _| w.set(w.get() + 1)));
    let now = navigator_core::tick::now_tick();
    let sooner = now + 8; // about 2 s
    let later = now + 16; // about 4 s
    let advance = |cx: &mut VisualTestContext, secs: u64| {
        cx.executor().advance_clock(Duration::from_secs(secs));
        cx.run_until_parked();
    };
    let deadline =
        |cx: &mut VisualTestContext| nav.read_with(cx, |v, _| v.fade.as_ref().map(|f| f.0));

    // A later deadline replaces the earlier one: nothing wakes the view at the old time.
    nav.update(cx, |v, cx| v.fade_arm(Some(sooner), cx));
    nav.update(cx, |v, cx| v.fade_arm(Some(later), cx));
    assert_eq!(deadline(cx), Some(later));
    let before = wakes.get();
    advance(cx, 3);
    assert_eq!(wakes.get(), before, "the old task still woke the view");
    assert_eq!(deadline(cx), Some(later));
    // The same deadline keeps the task. It wakes the view once, and the deadline is cleared, so
    // the next draw arms the next one.
    nav.update(cx, |v, cx| v.fade_arm(Some(later), cx));
    advance(cx, 3);
    assert_eq!(wakes.get(), before + 1);
    assert_eq!(deadline(cx), None);
    // `None` drops the task: no wake at the deadline.
    nav.update(cx, |v, cx| v.fade_arm(Some(later), cx));
    nav.update(cx, |v, cx| v.fade_arm(None, cx));
    let before = wakes.get();
    advance(cx, 10);
    assert_eq!((wakes.get(), deadline(cx)), (before, None));

    // Off and the Messages view drop the task at once, before any frame is drawn.
    nav.update(cx, |v, cx| {
        v.fade_arm(Some(later), cx);
        v.set_fresh_secs(0, cx);
        assert!(v.fade.is_none(), "Off kept the task");
        v.set_fresh_secs(20, cx);
        v.fade_arm(Some(later), cx);
    });
    cx.update(|w, cx| {
        nav.update(cx, |v, cx| {
            v.set_view(super::View::Messages, w, cx);
            assert!(v.fade.is_none(), "the Messages view kept the task");
            v.set_view(super::View::Tree, w, cx);
        })
    });

    // A fresh row that scrolls out of the laid-out range drops the task before its deadline.
    let fresh = navigator_core::tick::now_tick();
    nav.update(cx, |v, cx| {
        for i in 0..80 {
            // The oldest topic is last in the default order (new topics at the top): its row
            // is below the window at first.
            let (topic, fresh_tick) = if i == 0 {
                ("zzz".to_owned(), fresh)
            } else {
                (format!("t{i:02}"), 0)
            };
            v.store.insert(navigator_core::Incoming {
                generation: 0,
                topic: topic.into(),
                payload: "x".into(),
                qos: navigator_core::Qos::AtMostOnce,
                retain: false,
                props: navigator_core::MsgProps::default(),
                received_at: std::time::SystemTime::UNIX_EPOCH,
                protocol: navigator_core::net::Protocol::V5,
                seq: 0,
                fresh_tick,
            });
        }
        // The next merge would reserve the time of the rebuild that 80 inserts ask for.
        v.store.begin_batch();
        cx.notify();
    });
    assert_eq!(deadline(cx), None, "the fresh row is not on screen");
    let scroll = |cx: &mut VisualTestContext, ix: usize| {
        nav.update(cx, |v, cx| {
            v.tree_scroll
                .scroll_to_item_strict(ix, gpui_kit::ScrollStrategy::Bottom);
            cx.notify();
        });
        draw_twice(cx);
    };
    scroll(cx, 79);
    assert_eq!(deadline(cx), Some(fresh + 80), "the fresh row is on screen");
    scroll(cx, 0);
    assert_eq!(deadline(cx), None, "the task outlived the row on screen");
}

/// With a real broker: a topic and its parent levels turn fresh and go back after the time. The
/// fade timer runs only while a fresh row is on screen: not with Off, not in the Messages view,
/// and not after Clear. The colour of a selected row has the contrast that the theme rule needs.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
#[ignore = "local tier: waits real seconds for the timers of the tree"]
fn fresh_topics_turn_on_with_a_message_and_fade_with_one_timer(cx: &mut TestAppContext) {
    use std::cell::Cell;
    use std::rc::Rc;
    let (mut cx, nav) = start(cx);
    let cx = &mut cx;
    let root = format!("fresh{}", rid());
    let leaf = format!("{root}/a/b");
    subscribe(cx, &nav, &format!("{root}/#"));
    // 5 s (20 ticks) leave time, also on a loaded machine, for the publish result and for the
    // reset of the message rate (1.5 s after the last message) while the fade timer is armed.
    nav.update(cx, |v, cx| v.set_fresh_secs(5, cx));
    assert_eq!(nav.read_with(cx, |v, _| v.settings.ui.fresh_secs), 5);

    let deadline = |cx: &mut VisualTestContext| {
        draw_twice(cx);
        nav.read_with(cx, |v, _| v.fade.as_ref().map(|f| f.0))
    };
    let ticks = |cx: &mut VisualTestContext, topic: &str| {
        nav.read_with(cx, |v, _| {
            v.store
                .get(v.store.find(topic).expect("node"))
                .expect("view")
                .fresh
        })
    };

    publish(cx, &leaf, "one", true);
    wait(cx, "the first message", |cx| {
        nav.read_with(cx, |v, _| v.store.find(&leaf).is_some())
    });
    // The topic and its parents are fresh with the same tick. The root row is on screen, so the
    // timer waits for its fade tick (5 s are 20 ticks).
    let t = ticks(cx, &leaf);
    assert_ne!(t, 0);
    assert_eq!((ticks(cx, &root), ticks(cx, &format!("{root}/a"))), (t, t));

    // Other things also notify the view: the publish result and the reset of the message rate.
    // They must be done while the fade is still armed. Then only the fade task can notify.
    wait(cx, "the publish result and the rate reset", |cx| {
        nav.read_with(cx, |v, _| {
            let sending = (0..v.store.list_len()).any(|i| {
                matches!(
                    v.store.list_row(i),
                    Some(RowView::Message {
                        status: Some(navigator_core::store::SendStatus::Sending),
                        ..
                    })
                )
            });
            !sending && !v.rate.zero_pending
        })
    });
    // The test clock runs faster than real time, so a timer armed before this wait could already
    // have fired. The draw here arms it (again) for the rest of the real fresh time.
    assert_eq!(
        deadline(cx),
        Some(t + 20),
        "the fade timer waits for the fade tick"
    );
    // The timer itself wakes the view: no frame is forced until it did (a draw alone would also
    // clear a stale deadline). The test clock runs faster than real time, so the wake can come
    // early. Then the next draw arms the rest of the wait.
    let notified = Rc::new(Cell::new(0u32));
    let n = notified.clone();
    let _watch = cx.update(|_, cx| cx.observe(&nav, move |_, _| n.set(n.get() + 1)));
    wait(cx, "the fade timer to notify the view", |_| {
        notified.get() > 0
    });
    // The wake clears the task. The draw after it arms the next deadline, or none.
    wait(cx, "the fade", |cx| {
        deadline(cx).is_none() && navigator_core::tick::now_tick() >= t + 20
    });
    assert!(super::fresh_until(t, 20).is_some_and(|d| navigator_core::tick::now_tick() >= d));
    // Idle: no wake-up of the view after the last fade (the view notifies only for work). The
    // last notify of the fade itself may still be in flight, so the count starts after it.
    pass_time(cx, Duration::from_millis(500));
    let wakes = Rc::new(Cell::new(0u32));
    let w = wakes.clone();
    let _sub = cx.update(|_, cx| cx.observe(&nav, move |_, _| w.set(w.get() + 1)));
    pass_time(cx, Duration::from_millis(1500));
    assert_eq!(wakes.get(), 0, "the view woke with no fresh row");
    assert_eq!(deadline(cx), None);

    // Off: the row stays in the default colour and no timer runs.
    nav.update(cx, |v, cx| v.set_fresh_secs(0, cx));
    publish(cx, &leaf, "two", false);
    wait(cx, "the second message", |cx| ticks(cx, &leaf) > t);
    assert_eq!(deadline(cx), None);

    // The Messages view has no fade timer. The Tree view arms it again.
    nav.update(cx, |v, cx| v.set_fresh_secs(20, cx));
    assert!(deadline(cx).is_some());
    nav.update(cx, |v, cx| {
        v.view = View::Messages;
        cx.notify();
    });
    assert_eq!(deadline(cx), None);
    nav.update(cx, |v, cx| {
        v.view = View::Tree;
        cx.notify();
    });
    assert!(deadline(cx).is_some());

    // The colour of a selected fresh row, with and without the list focus, meets the rule.
    let ok = nav.update(cx, |v, cx| {
        let theme = gpui_kit::component::Theme::global(cx).clone();
        let colours = v.fresh_colours(&theme);
        let [normal, _, focused, unfocused] = crate::themes::row_surfaces(&theme);
        [
            (super::fresh_pick(&colours, false, true), normal),
            (super::fresh_pick(&colours, true, true), focused),
            (super::fresh_pick(&colours, true, false), unfocused),
        ]
        .into_iter()
        .all(|(fg, s)| super::contrast(fg, s.bg) >= crate::themes::FRESH_MIN_CONTRAST)
    });
    assert!(ok, "a fresh colour is below the contrast rule");

    // Clear: the new store has no fresh row, so the timer is gone at once.
    nav.update(cx, |v, cx| v.clear_messages(true, cx));
    assert!(nav.read_with(cx, |v, _| v.fade.is_none()));
    assert_eq!(deadline(cx), None);
}

/// The full topics of the rows that the Tree shows now.
fn tree_topics(cx: &mut VisualTestContext, nav: &Entity<Navigator>) -> Vec<String> {
    draw_twice(cx);
    nav.read_with(cx, |v, _| {
        v.store
            .rows()
            .iter()
            .filter_map(|id| v.store.get(*id).map(|n| n.topic.to_owned()))
            .collect()
    })
}

/// Opens the Sort menu with the pointer and chooses item `k` (0 based) with the keyboard. The menu
/// opens on the current choice, so Home goes to the first item.
fn choose_sort(cx: &mut VisualTestContext, k: usize) {
    click(cx, "sort-topics");
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_keystrokes(&format!("home {}enter", "down ".repeat(k)));
    cx.run_until_parked();
    // A live sort is a held walk: it publishes in a frame that the merge reserved.
    wait(cx, "the sort to publish", |cx| {
        draw_twice(cx);
        cx.update(|w, cx| {
            w.root::<Navigator>()
                .flatten()
                .is_none_or(|nav| !nav.read(cx).store.pending_publish())
        })
    });
}

fn tree_view(cx: &mut VisualTestContext, nav: &Entity<Navigator>) {
    cx.update(|w, cx| nav.update(cx, |v, cx| v.set_view(View::Tree, w, cx)));
    draw_twice(cx);
}

/// With a real broker: each item of the Sort menu gives its order. The choice is saved at once.
/// It stays through Clear and applies again with the saved settings. While paused, a choice waits
/// for Resume (the menu shows it as checked), and Clear keeps it.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn the_sort_menu_orders_the_tree_and_a_paused_choice_waits_for_resume(app: &mut TestAppContext) {
    use navigator_core::store::TreeSort;
    let (mut cx, nav) = start(app);
    let cx = &mut cx;
    let root = format!("sort{}", rid());
    subscribe(cx, &nav, &format!("{root}/#"));
    for (i, name) in ["b", "a", "c"].into_iter().enumerate() {
        let topic = format!("{root}/{name}");
        publish(cx, &topic, "x", i == 0);
        wait(cx, "the message", |cx| {
            nav.read_with(cx, |v, _| v.store.find(&topic).is_some())
        });
    }
    tree_view(cx, &nav);
    nav.update(cx, |v, cx| {
        let id = v.store.find(&root).expect("root");
        v.store.set_expanded(id, true);
        cx.notify();
    });
    let want = |names: [&str; 3]| -> Vec<String> {
        std::iter::once(root.clone())
            .chain(names.map(|n| format!("{root}/{n}")))
            .collect()
    };
    // The order of arrival is b, a, c. The default shows the newest first.
    assert_eq!(tree_topics(cx, &nav), want(["c", "a", "b"]));
    let items = [
        (TreeSort::NewAtBottom, ["b", "a", "c"]),
        (TreeSort::NameAsc, ["a", "b", "c"]),
        (TreeSort::NameDesc, ["c", "b", "a"]),
        (TreeSort::NewAtTop, ["c", "a", "b"]),
    ];
    for (k, (sort, names)) in [(1, items[0]), (2, items[1]), (3, items[2]), (0, items[3])] {
        choose_sort(cx, k);
        assert_eq!(nav.read_with(cx, |v, _| v.settings.ui.tree_sort), sort);
        assert_eq!(tree_topics(cx, &nav), want(names), "{sort:?}");
    }

    // Clear keeps the sort. A new epoch gets it too.
    choose_sort(cx, 2);
    nav.update(cx, |v, cx| v.clear_messages(true, cx));
    assert_eq!(
        nav.read_with(cx, |v, _| v.store.tree_sort()),
        TreeSort::NameAsc
    );
    choose_sort(cx, 3);
    // Paused: the choice waits. The old order stays on screen.
    for name in ["b", "a", "c"] {
        let topic = format!("{root}/{name}");
        publish(cx, &topic, "y", false);
        wait(cx, "the message", |cx| {
            nav.read_with(cx, |v, _| v.store.find(&topic).is_some())
        });
    }
    nav.update(cx, |v, cx| {
        let id = v.store.find(&root).expect("root");
        v.store.set_expanded(id, true);
        cx.notify();
    });
    assert_eq!(tree_topics(cx, &nav), want(["c", "b", "a"]));
    click(cx, "pause");
    wait(cx, "the paused snapshot", |cx| {
        draw_twice(cx);
        nav.read_with(cx, |v, _| !v.store.has_work())
    });
    choose_sort(cx, 1);
    nav.read_with(cx, |v, _| {
        assert_eq!(v.settings.ui.tree_sort, TreeSort::NewAtBottom, "not saved");
        assert_eq!(v.store.tree_sort(), TreeSort::NameDesc);
        assert_eq!(v.store.pending_tree_sort(), Some(TreeSort::NewAtBottom));
        assert_eq!(v.tree_sort_choice(), TreeSort::NewAtBottom);
    });
    assert_eq!(
        tree_topics(cx, &nav),
        want(["c", "b", "a"]),
        "moved while paused"
    );
    // Clear keeps the pause and the waiting choice.
    nav.update(cx, |v, cx| v.clear_messages(true, cx));
    nav.read_with(cx, |v, _| {
        assert_eq!(v.store.tree_sort(), TreeSort::NameDesc);
        assert_eq!(v.store.pending_tree_sort(), Some(TreeSort::NewAtBottom));
    });
    click(cx, "pause");
    draw_twice(cx);
    nav.read_with(cx, |v, _| {
        assert_eq!(v.store.tree_sort(), TreeSort::NewAtBottom);
        assert_eq!(v.store.pending_tree_sort(), None);
    });

    // A restart: the menu saved the sort through `persist()`. A new window starts with the file.
    let file = std::env::temp_dir().join(format!("nav-sort-{}.json", rid()));
    let (errors, _errors_rx) = tokio::sync::mpsc::channel(4);
    nav.update(cx, |v, _| {
        v.writer = Some(crate::persist::Writer::start(file.clone(), errors));
    });
    choose_sort(cx, 2);
    let mut done = nav.read_with(cx, |v, _| v.writer.as_ref().expect("writer").flush());
    wait(cx, "the settings file", |_| done.try_recv().is_ok());
    let load = navigator_core::settings::load(&file);
    std::fs::remove_file(&file).ok();
    assert_eq!(load.settings.ui.tree_sort, TreeSort::NameAsc);
    let (cx2, nav2) = open_load(app, load);
    assert_eq!(
        nav2.read_with(&cx2, |v, _| v.store.tree_sort()),
        TreeSort::NameAsc
    );
}

/// The Sort menu opens with the pointer and with the keyboard in a small window at 150 % zoom.
/// It chooses an item with Home and Down, then the first item with Up from the current choice.
/// Escape closes it and returns the focus.
#[gpui_kit::test]
fn the_sort_menu_works_with_pointer_and_keyboard_in_a_narrow_window(cx: &mut TestAppContext) {
    use navigator_core::store::TreeSort;
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    // The zoom is the theme font size: a redraw sets the rem size from it.
    cx.update(|_, cx| gpui_kit::component::Theme::global_mut(cx).font_size = px(24.));
    cx.simulate_resize(size(px(960.), px(600.)));
    tree_view(cx, &nav);
    assert_eq!(nav.read_with(cx, |v, _| v.rem), 24., "no 150 % zoom");
    let b = cx.debug_bounds("sort-topics").expect("the Sort button");
    let win = cx.update(|w, _| w.viewport_size());
    assert!(
        b.right() <= win.width && b.bottom() <= win.height,
        "the Sort button is outside the window: {b:?}"
    );
    let focus = nav.read_with(cx, |v, _| v.sort_focus.clone());
    let sort = |cx: &mut VisualTestContext| nav.read_with(cx, |v, _| v.store.tree_sort());
    // Pointer: open, Escape.
    click(cx, "sort-topics");
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        cx.update(|w, _| focus.is_focused(w)),
        "no focus after Escape"
    );
    // Keyboard: the fourth item, then the first item, each time from the button. The second time
    // the menu opens on the current choice, and the arrows start there.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_keystrokes("home down down down enter");
    cx.run_until_parked();
    assert_eq!(sort(cx), TreeSort::NameDesc);
    cx.update(|w, cx| focus.focus(w, cx));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_keystrokes("up up up enter");
    cx.run_until_parked();
    assert_eq!(sort(cx), TreeSort::NewAtTop);
    // Keyboard: open and close with Escape.
    cx.update(|w, cx| focus.focus(w, cx));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        cx.update(|w, _| focus.is_focused(w)),
        "no focus after Escape"
    );
    assert_eq!(sort(cx), TreeSort::NewAtTop);
}

/// Stores `n` topics `t00`... (the last one is the newest) like a merge does.
fn insert_topics(cx: &mut VisualTestContext, nav: &Entity<Navigator>, names: &[String]) {
    for name in names {
        insert_msg(cx, nav, name, "x");
    }
}

/// The index of the top visible row and the pixels of it above the viewport.
fn tree_top(cx: &mut VisualTestContext, nav: &Entity<Navigator>) -> (usize, f32) {
    nav.read_with(cx, |v, _| {
        let top = -f32::from(v.tree_scroll.0.borrow().base_handle.offset().y);
        super::top_row(top.max(0.), v.tree_paint.as_ref().map_or(28., |p| p.h))
    })
}

/// Scrolls the Tree to `top` pixels, as a wheel does (the offset is not clamped until a draw).
fn scroll_tree_to(cx: &mut VisualTestContext, nav: &Entity<Navigator>, top: f32) {
    nav.update(cx, |v, cx| {
        v.tree_scroll
            .0
            .borrow()
            .base_handle
            .set_offset(gpui_kit::point(px(0.), px(-top)));
        cx.notify();
    });
    draw_twice(cx);
}

/// The scroll checks of the Tree. `font` is the theme font size: 16 is the default zoom, and
/// 17 gives a row height of 29.75 px, which is not a whole pixel.
fn scroll_anchor_checks(cx: &mut TestAppContext, font: f32) {
    use navigator_core::store::TreeSort;
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    cx.update(|_, cx| gpui_kit::component::Theme::global_mut(cx).font_size = px(font));
    tree_view(cx, &nav);
    draw_twice(cx);
    let names: Vec<String> = (0..80).map(|i| format!("t{i:02}")).collect();
    insert_topics(cx, &nav, &names);
    draw_twice(cx);
    // At the top: the newest topic is the first row.
    assert_eq!(tree_top(cx, &nav), (0, 0.));
    insert_topics(cx, &nav, &["new0".to_owned()]);
    assert_eq!(tree_topics(cx, &nav)[0], "new0");
    assert_eq!(tree_top(cx, &nav), (0, 0.), "the list left the top");

    // Scrolled down by 40 rows and a part of a row. The measured row height is the unit.
    let h = nav.read_with(cx, |v, _| v.tree_paint.as_ref().expect("painted").h);
    assert!(
        font == 16. || (h - h.round()).abs() > 0.01,
        "row height {h}"
    );
    scroll_tree_to(cx, &nav, 40. * h + 9.);
    let (i, above) = tree_top(cx, &nav);
    assert_eq!((i, above.round()), (40, 9.), "row height {h}");
    let seen = tree_topics(cx, &nav)[i].clone();
    // Three topics come in above (as a merge: sample, then insert).
    for k in 0..3 {
        insert_topics(cx, &nav, &[format!("up{k}")]);
        draw_twice(cx);
        let (i, above) = tree_top(cx, &nav);
        assert_eq!(tree_topics(cx, &nav)[i], seen, "the top row changed");
        assert_eq!((i, above.round()), (41 + k, 9.), "the row moved");
    }

    // A wheel scroll to the top after the sample stays at the top: no row shift is added.
    nav.update(cx, |v, _| {
        v.tree_scroll
            .0
            .borrow()
            .base_handle
            .set_offset(gpui_kit::point(px(0.), px(0.)));
    });
    insert_topics(cx, &nav, &["up3".to_owned(), "up4".to_owned()]);
    draw_twice(cx);
    assert_eq!(tree_top(cx, &nav), (0, 0.), "the wheel top moved down");
    assert_eq!(tree_topics(cx, &nav)[0], "up4");
    // A wheel scroll that goes on after the sample keeps its pixels.
    scroll_tree_to(cx, &nav, 40. * h + 9.);
    let seen = tree_topics(cx, &nav)[tree_top(cx, &nav).0].clone();
    nav.update(cx, |v, _| {
        v.tree_scroll
            .0
            .borrow()
            .base_handle
            .set_offset(gpui_kit::point(px(0.), px(-(40. * h + 9. + 2.5 * h))));
    });
    insert_topics(cx, &nav, &["up5".to_owned()]);
    draw_twice(cx);
    let (i, above) = tree_top(cx, &nav);
    assert_eq!(
        tree_topics(cx, &nav)[i - 2],
        seen,
        "the wheel delta is lost"
    );
    assert!((above - (9. + 0.5 * h)).abs() < 0.6, "pixels {above}");

    // A sort change: the top topic keeps its place, found with the new order.
    scroll_tree_to(cx, &nav, 40. * h + 9.);
    let (before, seen) = (
        tree_top(cx, &nav),
        tree_topics(cx, &nav)[tree_top(cx, &nav).0].clone(),
    );
    nav.update(cx, |v, cx| {
        v.set_tree_sort(TreeSort::NameAsc, cx);
        // The rebuild is a held walk: the merge reserves its time (the old rows stay until then).
        assert!(v.store.walk_bound().is_some(), "the walk is not reserved");
    });
    wait(cx, "the walk", |cx| {
        draw_twice(cx);
        nav.read_with(cx, |v, _| !v.store.pending_publish())
    });
    let top = tree_top(cx, &nav);
    assert_eq!(tree_topics(cx, &nav)[top.0], seen, "another topic on top");
    assert!((top.1 - before.1).abs() < 0.6, "{top:?} {before:?}");
    nav.update(cx, |v, cx| v.set_tree_sort(TreeSort::NewAtTop, cx));
    nav.update(cx, |v, _| v.store.begin_batch());
    scroll_tree_to(cx, &nav, 0.);

    // Two rows of the viewport go (a branch closes): the next row that survives keeps its place.
    let low: Vec<String> = (0..40).map(|i| format!("m{i:02}")).collect();
    let mid: Vec<String> = (0..4).map(|i| format!("g/x{i}")).collect();
    let high: Vec<String> = (0..40).map(|i| format!("n{i:02}")).collect();
    for set in [&low, &mid, &high] {
        insert_topics(cx, &nav, set);
    }
    nav.update(cx, |v, cx| {
        let g = v.store.find("g").expect("g");
        v.store.set_expanded(g, true);
        cx.notify();
    });
    let rows = tree_topics(cx, &nav);
    let at = rows.iter().position(|t| t == "g/x3").expect("row");
    scroll_tree_to(cx, &nav, at as f32 * h + 5.);
    assert_eq!(tree_top(cx, &nav).0, at);
    let g = nav.read_with(cx, |v, _| v.store.find("g").expect("g"));
    nav.update(cx, |v, cx| {
        v.store.set_expanded(g, false);
        v.kick_work();
        cx.notify();
    });
    draw_twice(cx);
    let (i, above) = tree_top(cx, &nav);
    let rows = tree_topics(cx, &nav);
    // g/x3..g/x0 are gone. The row after them was 4 rows below the top: it stays there.
    let survivor = rows.iter().position(|t| t == "m39").expect("m39");
    assert_eq!(survivor, i + 4, "the survivor moved");
    assert_eq!(above.round(), 5., "the pixels moved");

    // A reveal wins over the anchor, and it is resolved against the published rows.
    nav.update(cx, |v, cx| {
        let id = v.store.find("t30").expect("topic");
        v.tree_reveal = Some(super::TreeReveal {
            epoch: v.store.epoch(),
            node: id,
            strategy: gpui_kit::ScrollStrategy::Top,
        });
        cx.notify();
    });
    insert_topics(cx, &nav, &["a-second".to_owned()]);
    draw_twice(cx);
    // The top strategy of GPUI can leave one row above the topic.
    let at = tree_topics(cx, &nav)
        .iter()
        .position(|t| t == "t30")
        .expect("row");
    let top = tree_top(cx, &nav).0;
    assert!(top <= at && at <= top + 1, "top {top}, topic at {at}");
    // Clear with an anchor and a reveal pending drops both.
    scroll_tree_to(cx, &nav, 10. * h + 3.);
    nav.update(cx, |v, cx| {
        let id = v.store.find("t20").expect("topic");
        v.tree_reveal = Some(super::TreeReveal {
            epoch: v.store.epoch(),
            node: id,
            strategy: gpui_kit::ScrollStrategy::Top,
        });
        assert!(v.tree_paint.is_some(), "nothing painted");
        v.clear_messages(true, cx);
        assert!(v.tree_paint.is_none() && v.tree_reveal.is_none());
    });
    insert_topics(cx, &nav, &["after".to_owned()]);
    draw_twice(cx);
    assert_eq!(tree_top(cx, &nav), (0, 0.));
}

/// New topics above the viewport do not move the visible rows (the default order shows new topics
/// at the top). At the top of the list the new topic shows at the top. A reveal wins. A sort
/// change and a closed branch keep the visible rows.
#[gpui_kit::test]
fn a_new_topic_above_the_viewport_keeps_the_visible_rows_and_at_the_top_it_shows(
    cx: &mut TestAppContext,
) {
    scroll_anchor_checks(cx, 16.);
}

/// The same with a row height that is not a whole pixel (29.75 px).
#[gpui_kit::test]
#[cfg_attr(
    feature = "broker-tests",
    ignore = "local tier: layout and focus detail"
)]
fn the_tree_anchor_holds_with_a_fractional_row_height(cx: &mut TestAppContext) {
    scroll_anchor_checks(cx, 17.);
}

/// A reveal of a topic that a new paused snapshot will show stays pending while the snapshot
/// builds. It ends when the snapshot is published, with the row in view.
#[gpui_kit::test]
fn a_reveal_waits_for_the_paused_snapshot_that_opens_its_ancestors(cx: &mut TestAppContext) {
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    tree_view(cx, &nav);
    insert_topics(cx, &nav, &["x/y/z".to_owned()]);
    let fill: Vec<String> = (0..60).map(|i| format!("f{i:02}")).collect();
    insert_topics(cx, &nav, &fill);
    draw_twice(cx);
    nav.update(cx, |v, cx| {
        v.store.set_paused(true);
        v.kick_work();
        cx.notify();
    });
    wait(cx, "the first snapshot", |cx| {
        draw_twice(cx);
        nav.read_with(cx, |v, _| !v.store.has_work())
    });
    nav.update(cx, |v, cx| {
        let z = v.store.find("x/y/z").expect("z");
        // The ancestors open: a new snapshot starts. The reveal names the topic now.
        for p in ["x", "x/y"] {
            let id = v.store.find(p).expect("ancestor");
            v.store.set_expanded(id, true);
        }
        assert!(v.store.has_work(), "no new snapshot");
        v.kick_work();
        v.tree_reveal = Some(super::TreeReveal {
            epoch: v.store.epoch(),
            node: z,
            strategy: gpui_kit::ScrollStrategy::Center,
        });
        cx.notify();
    });
    // The first draw is before the snapshot is complete: the reveal stays.
    cx.update(|w, cx| w.draw(cx).clear(cx));
    assert!(
        nav.read_with(cx, |v, _| v.tree_reveal.is_some()),
        "the reveal ended before its row"
    );
    wait(cx, "the new snapshot", |cx| {
        draw_twice(cx);
        nav.read_with(cx, |v, _| v.tree_reveal.is_none())
    });
    assert!(tree_topics(cx, &nav).contains(&"x/y/z".to_owned()));
}

/// Starts a Tree with 80 topics `t00`... in name order, scrolled to row 40 and 9 px. Returns the
/// row height.
fn name_ordered_tree(cx: &mut VisualTestContext, nav: &Entity<Navigator>) -> f32 {
    use navigator_core::store::TreeSort;
    tree_view(cx, nav);
    let names: Vec<String> = (0..80).map(|i| format!("t{i:02}")).collect();
    insert_topics(cx, nav, &names);
    nav.update(cx, |v, cx| v.set_tree_sort(TreeSort::NameAsc, cx));
    wait(cx, "the walk", |cx| {
        draw_twice(cx);
        nav.read_with(cx, |v, _| !v.store.pending_publish())
    });
    let h = nav.read_with(cx, |v, _| v.tree_paint.as_ref().expect("painted").h);
    scroll_tree_to(cx, nav, 40. * h + 9.);
    h
}

/// Wheel scrolls, inserts, a pause and a zoom in one Tree of 80 topics. It needs no broker.
#[gpui_kit::test]
fn the_tree_keeps_its_viewport_through_wheels_inserts_a_pause_and_a_zoom(cx: &mut TestAppContext) {
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    let h = name_ordered_tree(cx, &nav);
    // Each check starts at row 40 and 9 px.
    let back = |cx: &mut VisualTestContext| scroll_tree_to(cx, &nav, 40. * h + 9.);
    pending_wheel_check(cx, &nav, h);
    back(cx);
    small_scroll_up_check(cx, &nav, h);
    back(cx);
    bottom_wheel_check(cx, &nav, h);
    back(cx);
    paused_root_check(cx, &nav, h);
    nav.update(cx, |v, _| v.store.set_paused(false));
    wait(cx, "the walk after the pause", |cx| {
        draw_twice(cx);
        nav.read_with(cx, |v, _| !v.store.pending_publish())
    });
    back(cx);
    zoom_check(cx, &nav);
}

/// A wheel scroll that is not painted yet, and an insert between the painted top row and the
/// row that the wheel reached: the viewport shows the row that the wheel reached.
fn pending_wheel_check(cx: &mut VisualTestContext, nav: &Entity<Navigator>, h: f32) {
    assert_eq!(tree_topics(cx, nav)[tree_top(cx, nav).0 + 10], "t50");
    nav.update(cx, |v, _| {
        v.tree_scroll
            .0
            .borrow()
            .base_handle
            .set_offset(gpui_kit::point(px(0.), px(-(50. * h + 9.))));
    });
    // "t42x" sorts between t42 and t43: below the old top row, above the row of the wheel.
    insert_topics(cx, nav, &["t42x".to_owned()]);
    draw_twice(cx);
    let (i, above) = tree_top(cx, nav);
    assert_eq!(
        tree_topics(cx, nav)[i],
        "t50",
        "another row after the wheel"
    );
    assert!((above - 9.).abs() < 0.6, "pixels {above}");
}

/// Pause with the live rows still on screen (the snapshot is not built yet): a new topic above
/// the viewport does not move it.
fn paused_root_check(cx: &mut VisualTestContext, nav: &Entity<Navigator>, h: f32) {
    use navigator_core::store::TreeSort;
    nav.update(cx, |v, cx| {
        // The first paused snapshot is not built: the Tree shows the live rows.
        v.store.set_paused(true);
        v.set_tree_sort(TreeSort::NameAsc, cx);
    });
    let (before, seen) = (
        tree_top(cx, nav),
        tree_topics(cx, nav)[tree_top(cx, nav).0].clone(),
    );
    insert_topics(cx, nav, &["b-root".to_owned()]);
    draw_twice(cx);
    let top = tree_top(cx, nav);
    assert_eq!(tree_topics(cx, nav)[top.0], seen, "another topic on top");
    assert!(
        (top.1 - before.1).abs() < 0.6 && top.0 >= before.0,
        "{top:?} {before:?} {h}"
    );
}

/// A small wheel scroll up (the row above the painted top) and then an insert above the viewport
/// keep the topic under the pointer.
fn small_scroll_up_check(cx: &mut VisualTestContext, nav: &Entity<Navigator>, h: f32) {
    let want = tree_topics(cx, nav)[38].clone();
    wheel_tree_to(cx, nav, 38. * h + 9.);
    insert_topics(cx, nav, &["a-root".to_owned()]);
    draw_twice(cx);
    let (i, above) = tree_top(cx, nav);
    assert_eq!(
        tree_topics(cx, nav)[i],
        want,
        "another topic after the wheel"
    );
    assert!((above - 9.).abs() < 0.6, "pixels {above}");
}

/// A viewport at the bottom with a wheel down that is not painted, and a row appended below:
/// the excess of the wheel does not scroll into the new row.
fn bottom_wheel_check(cx: &mut VisualTestContext, nav: &Entity<Navigator>, h: f32) {
    let max = nav.read_with(cx, |v, _| {
        f32::from(v.tree_scroll.0.borrow().base_handle.max_offset().y)
    });
    scroll_tree_to(cx, nav, max);
    let (before, want) = (
        tree_top(cx, nav),
        tree_topics(cx, nav)[tree_top(cx, nav).0].clone(),
    );
    wheel_tree_to(cx, nav, max + 5. * h);
    // "zz" sorts last: it goes below the viewport.
    insert_topics(cx, nav, &["zz".to_owned()]);
    draw_twice(cx);
    let top = tree_top(cx, nav);
    assert_eq!(tree_topics(cx, nav)[top.0], want, "the viewport moved");
    assert!((top.1 - before.1).abs() < 0.6, "{top:?} {before:?}");
}

/// A change of the zoom while the Tree is scrolled deep keeps the topic at the top.
fn zoom_check(cx: &mut VisualTestContext, nav: &Entity<Navigator>) {
    let want = tree_topics(cx, nav)[tree_top(cx, nav).0].clone();
    cx.update(|_, cx| gpui_kit::component::Theme::global_mut(cx).font_size = px(24.));
    draw_twice(cx);
    draw_twice(cx);
    let top = tree_top(cx, nav).0;
    assert_eq!(
        tree_topics(cx, nav)[top],
        want,
        "another topic after the zoom"
    );
}

/// Sets the Tree scroll as a wheel does, with no draw.
fn wheel_tree_to(cx: &mut VisualTestContext, nav: &Entity<Navigator>, top: f32) {
    nav.update(cx, |v, _| {
        v.tree_scroll
            .0
            .borrow()
            .base_handle
            .set_offset(gpui_kit::point(px(0.), px(-top)));
    });
}

/// Publishes `topic` through the net thread (no composer), like a second client.
#[cfg(feature = "broker-tests")]
fn send_to(cx: &mut VisualTestContext, nav: &Entity<Navigator>, topic: &str) {
    use navigator_core::net::{Command, Outgoing};
    use navigator_core::{MsgProps, Qos};
    nav.update(cx, |v, _| {
        let out = Outgoing {
            op_id: u64::MAX,
            topic: topic.to_owned(),
            payload: "x".into(),
            qos: Qos::AtMostOnce,
            retain: false,
            props: MsgProps::default(),
        };
        v.net.send(Command::Publish(Box::new(out))).expect("send");
    });
}

/// A started window in a recency sort (first) with the topics `a`, `b`, `c` under a new root,
/// newest message last, so the order is c, b, a. `ms` is the reorder time. The root is open.
#[cfg(feature = "broker-tests")]
fn recency_tree(
    app: &mut TestAppContext,
    ms: u32,
) -> (VisualTestContext, Entity<Navigator>, String) {
    use navigator_core::store::TreeSort;
    let (mut cx, nav) = start(app);
    let c = &mut cx;
    let root = format!("rec{}", rid());
    subscribe(c, &nav, &format!("{root}/#"));
    nav.update(c, |v, cx| {
        v.set_reorder_ms(ms, cx);
        v.set_tree_sort(TreeSort::RecentFirst, cx);
    });
    tree_view(c, &nav);
    for n in ["a", "b", "c"] {
        let topic = format!("{root}/{n}");
        send_to(c, &nav, &topic);
        wait(c, "the message", |c| {
            nav.read_with(c, |v, _| v.store.find(&topic).is_some())
        });
    }
    nav.update(c, |v, cx| {
        let id = v.store.find(&root).expect("root");
        v.store.set_expanded(id, true);
        cx.notify();
    });
    let want = ["c", "b", "a"].map(String::from).to_vec();
    wait(c, "the first order", |c| leaves(c, &nav, &root) == want);
    (cx, nav, root)
}

/// The short names of the children of `root`, in the rows after a draw.
#[cfg(feature = "broker-tests")]
fn leaves(cx: &mut VisualTestContext, nav: &Entity<Navigator>, root: &str) -> Vec<String> {
    let prefix = format!("{root}/");
    tree_topics(cx, nav)
        .into_iter()
        .filter_map(|t| t.strip_prefix(&prefix).map(str::to_owned))
        .collect()
}

/// The middle of the row of `topic` in the window.
#[cfg(feature = "broker-tests")]
fn row_center(
    cx: &mut VisualTestContext,
    nav: &Entity<Navigator>,
    topic: &str,
) -> gpui_kit::Point<gpui_kit::Pixels> {
    let id = nav.read_with(cx, |v, _| v.store.find(topic).expect("the topic"));
    cx.debug_bounds(format!("tree-{}", super::node_key(id)).leak())
        .expect("the row")
        .center()
}

/// `order` with `name` moved to the front.
#[cfg(feature = "broker-tests")]
fn front(order: &[String], name: &str) -> Vec<String> {
    std::iter::once(name.to_owned())
        .chain(order.iter().filter(|n| *n != name).cloned())
        .collect()
}

/// The message count of the topic is `n` in the store (the merge ran), whatever the rows show.
#[cfg(feature = "broker-tests")]
fn counted(cx: &mut VisualTestContext, nav: &Entity<Navigator>, topic: &str, n: u64) -> bool {
    nav.read_with(cx, |v, _| {
        v.store
            .find(topic)
            .and_then(|id| v.store.get(id))
            .is_some_and(|node| node.subtree_msgs >= n)
    })
}

/// Sends one message to `topic` and waits until the store counts it (the rows may not show it).
#[cfg(feature = "broker-tests")]
fn send_counted(cx: &mut VisualTestContext, nav: &Entity<Navigator>, topic: &str) {
    let now = |cx: &mut VisualTestContext| {
        nav.read_with(cx, |v, _| {
            v.store
                .find(topic)
                .and_then(|id| v.store.get(id))
                .map_or(0, |n| n.subtree_msgs)
        })
    };
    let before = now(cx);
    send_to(cx, nav, topic);
    wait(cx, "the message", |cx| counted(cx, nav, topic, before + 1));
}

/// Waits for the rows to show `want`. Returns the time of the change.
#[cfg(feature = "broker-tests")]
fn reordered(
    cx: &mut VisualTestContext,
    nav: &Entity<Navigator>,
    root: &str,
    want: &[String],
) -> Instant {
    wait(cx, "the step", |cx| leaves(cx, nav, root) == want);
    Instant::now()
}

/// The recency step (P3b), with a real broker: it runs after the interval, two reorders are at
/// least the interval apart, and a key, a mouse press and the narrow details sheet hold it. When
/// the hold ends, the held step runs with no more traffic.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
#[ignore = "local tier: waits real seconds for the timers of the tree"]
fn a_recency_step_waits_for_its_interval_and_for_every_hold(app: &mut TestAppContext) {
    use gpui_kit::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent};
    let (mut cx, nav, root) = recency_tree(app, 1000);
    let cx = &mut cx;
    let topic = |n: &str| format!("{root}/{n}");
    let mut order: Vec<String> = ["c", "b", "a"].map(String::from).to_vec();
    let send = |cx: &mut VisualTestContext, n: &str| send_counted(cx, &nav, &topic(n));

    // The interval. The first step after a quiet time runs at once. The next one waits.
    pass_time(cx, Duration::from_millis(1200));
    let t0 = nav.read_with(cx, |v, _| v.step.last());
    send(cx, "a");
    order = front(&order, "a");
    reordered(cx, &nav, &root, &order);
    let first = nav.read_with(cx, |v, _| v.step.last());
    assert_ne!(first, t0, "the step did not count as a walk");
    send(cx, "b");
    pass_time(cx, Duration::from_millis(400));
    assert_eq!(
        leaves(cx, &nav, &root),
        order,
        "the order moved inside the interval"
    );
    order = front(&order, "b");
    reordered(cx, &nav, &root, &order);
    let second = nav.read_with(cx, |v, _| v.step.last());
    let gap = second.zip(first).map(|(b, a)| b - a).expect("two steps");
    assert!(
        gap >= Duration::from_millis(990),
        "two reorders only {gap:?} apart"
    );

    // A key holds the step for 1 s. No traffic after the message: the timer runs the step.
    pass_time(cx, Duration::from_millis(1200));
    cx.update(|w, cx| nav.update(cx, |v, cx| v.list_focus.focus(w, cx)));
    cx.simulate_keystrokes("down");
    let key = Instant::now();
    send(cx, "c");
    pass_time(cx, Duration::from_millis(500));
    assert_eq!(
        leaves(cx, &nav, &root),
        order,
        "a step ran during the key hold"
    );
    order = front(&order, "c");
    let at = reordered(cx, &nav, &root, &order);
    assert!(
        at - key >= Duration::from_millis(950),
        "the step ran {:?} after the key",
        at - key
    );
    assert!(nav.read_with(cx, |v, _| v.step.timer_at().is_none()));

    // A mouse press holds the step to the release, longer than the interval.
    pass_time(cx, Duration::from_millis(1200));
    let at = row_center(cx, &nav, &topic("a"));
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        click_count: 1,
        ..Default::default()
    });
    assert!(nav.read_with(cx, |v, _| v.step.pressed()));
    send(cx, "a");
    pass_time(cx, Duration::from_millis(1600));
    assert_eq!(
        leaves(cx, &nav, &root),
        order,
        "a step ran during the press"
    );
    assert!(
        nav.read_with(cx, |v, _| v.step.timer_at().is_none()),
        "a timer in a press"
    );
    cx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: at,
        click_count: 1,
        ..Default::default()
    });
    assert!(!nav.read_with(cx, |v, _| v.step.pressed()));
    order = front(&order, "a");
    reordered(cx, &nav, &root, &order);

    // A mouse move with no button down ends a press that had no release.
    let at = row_center(cx, &nav, &topic("b"));
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        click_count: 1,
        ..Default::default()
    });
    assert!(nav.read_with(cx, |v, _| v.step.pressed()));
    cx.simulate_event(MouseMoveEvent {
        position: at,
        pressed_button: None,
        modifiers: Modifiers::none(),
    });
    assert!(
        !nav.read_with(cx, |v, _| v.step.pressed()),
        "a move did not end the press"
    );

    // The narrow details sheet holds the step. Escape ends the hold.
    cx.simulate_resize(size(px(800.), px(600.)));
    draw_twice(cx);
    pass_time(cx, Duration::from_millis(1200));
    let at = row_center(cx, &nav, &topic("c"));
    cx.simulate_click(at, Modifiers::none());
    draw_twice(cx);
    cx.run_until_parked();
    assert!(nav.read_with(cx, |v, _| v.sheet_open), "no details sheet");
    pass_time(cx, Duration::from_millis(1200));
    send(cx, "b");
    pass_time(cx, Duration::from_millis(1600));
    assert_eq!(leaves(cx, &nav, &root), order, "a step ran under the sheet");
    assert!(
        nav.read_with(cx, |v, _| v.step.timer_at().is_none()),
        "a timer under the sheet"
    );
    cx.simulate_keystrokes("escape");
    settle_dialog(cx);
    assert!(!nav.read_with(cx, |v, _| v.sheet_open));
    order = front(&order, "b");
    reordered(cx, &nav, &root, &order);

    // A resize to the wide layout closes the sheet and runs the held step too.
    let at = row_center(cx, &nav, &topic("c"));
    cx.simulate_click(at, Modifiers::none());
    draw_twice(cx);
    cx.run_until_parked();
    assert!(nav.read_with(cx, |v, _| v.sheet_open), "no details sheet");
    pass_time(cx, Duration::from_millis(1200));
    send(cx, "a");
    pass_time(cx, Duration::from_millis(800));
    assert_eq!(leaves(cx, &nav, &root), order, "a step ran under the sheet");
    cx.simulate_resize(size(px(1400.), px(900.)));
    draw_twice(cx);
    settle_dialog(cx);
    order = front(&order, "a");
    reordered(cx, &nav, &root, &order);
}

/// With Instant, the order changes at most 4 times in a second, and the visible reorders are at
/// least 250 ms apart, also with a message in each frame.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn instant_reorders_at_most_four_times_a_second(app: &mut TestAppContext) {
    let (mut cx, nav, root) = recency_tree(app, 0);
    let cx = &mut cx;
    pass_time(cx, Duration::from_millis(400));
    let mut steps: Vec<Instant> = Vec::new();
    let end = Instant::now() + Duration::from_millis(2500);
    let mut k = 0usize;
    while Instant::now() < end {
        let topic = format!("{root}/{}", ["a", "b", "c"][k % 3]);
        k += 1;
        send_to(cx, &nav, &topic);
        pass_time(cx, Duration::from_millis(30));
        draw_twice(cx);
        if let Some(t) = nav.read_with(cx, |v, _| v.step.last())
            && steps.last() != Some(&t)
        {
            steps.push(t);
        }
    }
    assert!(steps.len() >= 4, "only {} steps", steps.len());
    assert!(steps.len() <= 11, "{} steps in 2.5 s", steps.len());
    for w in steps.windows(2) {
        assert!(
            w[1] - w[0] >= Duration::from_millis(245),
            "two reorders {:?} apart",
            w[1] - w[0]
        );
    }
}

/// The step timer starts from a change and ends with it: no timer and no wake-up with no traffic,
/// paused, hidden or in the Messages view, and a drop on a static sort and on Clear. A gate that
/// opens runs the overdue step at once.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
#[ignore = "local tier: waits real seconds for the timers of the tree"]
fn the_step_timer_runs_only_for_a_step_that_waits(app: &mut TestAppContext) {
    use navigator_core::store::TreeSort;
    use std::cell::Cell;
    use std::rc::Rc;
    let (mut cx, nav, root) = recency_tree(app, 1000);
    let cx = &mut cx;
    let topic = |n: &str| format!("{root}/{n}");
    let mut order: Vec<String> = ["c", "b", "a"].map(String::from).to_vec();
    // The fade timer is not under test here (it fires early on the fast test clock).
    nav.update(cx, |v, cx| v.set_fresh_secs(0, cx));
    let send = |cx: &mut VisualTestContext, n: &str| send_counted(cx, &nav, &topic(n));
    let timer = |cx: &mut VisualTestContext| nav.read_with(cx, |v, _| v.step.timer_at());

    // No traffic: no timer and no wake-up of the view.
    // The reset of the message rate (one notify) comes first.
    wait(cx, "the rate to reset", |cx| {
        nav.read_with(cx, |v, _| !v.rate.zero_pending)
    });
    pass_time(cx, Duration::from_millis(1500));
    assert!(timer(cx).is_none());
    let wakes = Rc::new(Cell::new(0u32));
    let w = wakes.clone();
    let _sub = cx.update(|_, cx| cx.observe(&nav, move |_, _| w.set(w.get() + 1)));
    pass_time(cx, Duration::from_millis(1500));
    assert_eq!(wakes.get(), 0, "the view woke with no traffic");

    // Paused: no step and no timer. Resume runs the overdue step at once.
    click(cx, "pause");
    draw_twice(cx);
    // Paused, the store shows the counts of the snapshot: wait for the net queue to empty.
    send_to(cx, &nav, &topic("a"));
    pass_time(cx, Duration::from_millis(300));
    pass_time(cx, Duration::from_millis(1500));
    assert!(timer(cx).is_none(), "a timer while paused");
    assert_eq!(leaves(cx, &nav, &root), order);
    click(cx, "pause");
    order = front(&order, "a");
    reordered(cx, &nav, &root, &order);

    // Hidden: no timer. A shown window runs the overdue step.
    nav.update(cx, |v, cx| {
        v.visible = false;
        v.step_arm(cx);
    });
    send(cx, "b");
    pass_time(cx, Duration::from_millis(1500));
    assert!(timer(cx).is_none(), "a timer in a hidden window");
    nav.update(cx, |v, cx| {
        v.visible = true;
        v.step_arm(cx);
    });
    order = front(&order, "b");
    reordered(cx, &nav, &root, &order);

    // The Messages view: no timer. The Tree view runs the step.
    nav.update(cx, |v, cx| {
        let w = cx.entity();
        let _ = w;
        v.view = View::Messages;
        v.step_arm(cx);
    });
    send(cx, "c");
    pass_time(cx, Duration::from_millis(1500));
    assert!(timer(cx).is_none(), "a timer in the Messages view");
    tree_view(cx, &nav);
    order = front(&order, "c");
    reordered(cx, &nav, &root, &order);

    // A timer waits inside a hold (a key). A static sort drops it, and so does Clear.
    pass_time(cx, Duration::from_millis(1200));
    cx.update(|w, cx| nav.update(cx, |v, cx| v.list_focus.focus(w, cx)));
    cx.simulate_keystrokes("down");
    send(cx, "a");
    assert!(timer(cx).is_some(), "no timer inside the hold");
    nav.update(cx, |v, cx| v.set_tree_sort(TreeSort::NameAsc, cx));
    assert!(timer(cx).is_none(), "the static sort kept the timer");
    nav.update(cx, |v, cx| v.set_tree_sort(TreeSort::RecentFirst, cx));
    draw_twice(cx);
    pass_time(cx, Duration::from_millis(1200));
    cx.simulate_keystrokes("down");
    send(cx, "b");
    assert!(timer(cx).is_some(), "no timer inside the hold");
    nav.update(cx, |v, cx| v.clear_messages(true, cx));
    assert!(timer(cx).is_none(), "Clear kept the timer");
}

/// The Reorder submenu is in the Sort menu of a recency sort only, and the keyboard reaches it in
/// a 960 x 600 window at 150 % zoom. The choice is saved and the check follows it.
#[gpui_kit::test]
fn the_reorder_submenu_shows_for_the_recency_sorts_only(cx: &mut TestAppContext) {
    use navigator_core::store::TreeSort;
    let (mut cx, nav) = open(cx);
    let cx = &mut cx;
    cx.update(|_, cx| gpui_kit::component::Theme::global_mut(cx).font_size = px(24.));
    cx.simulate_resize(size(px(960.), px(600.)));
    tree_view(cx, &nav);
    let focus = nav.read_with(cx, |v, _| v.sort_focus.clone());
    let open_menu = |cx: &mut VisualTestContext| {
        cx.update(|w, cx| focus.focus(w, cx));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        draw_twice(cx);
    };
    let ms = |cx: &mut VisualTestContext| nav.read_with(cx, |v, _| v.settings.ui.reorder_ms);
    // A static sort: the item after the last sort is not there. The keys go to the first item.
    open_menu(cx);
    cx.simulate_keystrokes("home down down down down down down enter");
    cx.run_until_parked();
    assert_ne!(ms(cx), 3000, "the static sort has a Reorder item");
    assert_ne!(
        nav.read_with(cx, |v, _| v.store.tree_sort()),
        TreeSort::RecentLast
    );
    nav.update(cx, |v, cx| v.set_tree_sort(TreeSort::RecentFirst, cx));
    draw_twice(cx);
    // A recency sort: the last item is "Reorder". Its first item has the focus when it opens, so
    // three more steps reach 3 s (Instant, 1 s, 2 s, 3 s, 5 s). Choose it with the keyboard.
    open_menu(cx);
    cx.simulate_keystrokes("end enter");
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_keystrokes("down down down enter");
    cx.run_until_parked();
    assert_eq!(ms(cx), 3000);
    assert_eq!(
        nav.read_with(cx, |v, _| v.store.tree_sort()),
        TreeSort::RecentFirst
    );
}

/// The short names of the children of `root` in the published rows. It draws nothing: it shows
/// what the app itself published.
#[cfg(feature = "broker-tests")]
fn published(cx: &mut VisualTestContext, nav: &Entity<Navigator>, root: &str) -> Vec<String> {
    let prefix = format!("{root}/");
    nav.read_with(cx, |v, _| {
        v.store
            .rows()
            .iter()
            .filter_map(|id| v.store.get(*id))
            .filter_map(|n| n.topic.strip_prefix(&prefix).map(str::to_owned))
            .collect()
    })
}

/// A held, dirty tree stays quiet, and the trailing step comes from the frames that the app asks
/// for. The test draws only when the app has asked (a notify) and never reads through a draw.
/// A press with a dirty order does not wake the view (the loop sleeps). A real wheel event near the
/// deadline extends the hold. A step that has no timer when an input comes gets one.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
#[ignore = "local tier: waits real seconds for the timers of the tree"]
fn a_held_dirty_tree_is_quiet_and_the_trailing_step_comes_from_app_frames(
    app: &mut TestAppContext,
) {
    use gpui_kit::{MouseButton, MouseDownEvent, MouseUpEvent, ScrollDelta, ScrollEvent, point};
    use std::cell::Cell;
    use std::rc::Rc;
    let (mut cx, nav, root) = recency_tree(app, 1000);
    let cx = &mut cx;
    let topic = |n: &str| format!("{root}/{n}");
    // The fade timer is not under test here.
    nav.update(cx, |v, cx| v.set_fresh_secs(0, cx));
    let order: Vec<String> = ["c", "b", "a"].map(String::from).to_vec();
    let wakes = Rc::new(Cell::new(0u32));
    let w = wakes.clone();
    let _sub = cx.update(|_, cx| cx.observe(&nav, move |_, _| w.set(w.get() + 1)));
    // The frames that the app asks for: a draw only after a notify.
    let frames = |cx: &mut VisualTestContext, last: &mut u32| {
        if wakes.get() != *last {
            *last = wakes.get();
            cx.update(|w, cx| {
                w.draw(cx).clear(cx);
            });
        }
    };

    // A press with a dirty order: the loop sleeps. Frames come only for the message itself.
    pass_time(cx, Duration::from_millis(1200));
    let at = row_center(cx, &nav, &topic("a"));
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        click_count: 1,
        ..Default::default()
    });
    // `seen` starts before the message, so the draw of its merge frame is a frame of the app.
    let mut seen = wakes.get();
    send_counted(cx, &nav, &topic("a"));
    frames(cx, &mut seen);
    // The message rate goes back to 0 after 1.5 s (one notify): wait for it to end.
    wait(cx, "the rate to reset", |cx| {
        frames(cx, &mut seen);
        nav.read_with(cx, |v, _| !v.rate.zero_pending)
    });
    pass_time(cx, Duration::from_millis(100));
    frames(cx, &mut seen);
    let settled = wakes.get();
    let end = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < end {
        pass_time(cx, Duration::from_millis(50));
        frames(cx, &mut seen);
    }
    assert_eq!(wakes.get(), settled, "a held dirty tree woke the view");
    assert_eq!(published(cx, &nav, &root), order);
    // The release is outside the tree. The window sees it. The hold goes on for 1 s, then the
    // step runs from the frames of the app.
    let release = Instant::now();
    cx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: gpui_kit::point(px(1.), px(1.)),
        click_count: 1,
        ..Default::default()
    });
    assert!(!nav.read_with(cx, |v, _| v.step.pressed()));
    let want = front(&order, "a");
    let end = Instant::now() + Duration::from_secs(5);
    while published(cx, &nav, &root) != want {
        assert!(Instant::now() < end, "no trailing step");
        pass_time(cx, Duration::from_millis(20));
        frames(cx, &mut seen);
    }
    assert!(
        release.elapsed() >= Duration::from_millis(950),
        "the step ran {:?} after the release",
        release.elapsed()
    );

    // A wheel near the deadline extends the hold.
    pass_time(cx, Duration::from_millis(1200));
    frames(cx, &mut seen);
    let mut order = want;
    cx.update(|w, cx| nav.update(cx, |v, cx| v.list_focus.focus(w, cx)));
    cx.simulate_keystrokes("down");
    let key = Instant::now();
    send_counted(cx, &nav, &topic("b"));
    // A step with no timer, then an input: the input arms one.
    nav.update(cx, |v, _| v.step.drop_timer());
    nav.update(cx, |v, cx| v.hold_input(cx));
    assert!(
        nav.read_with(cx, |v, _| v.step.timer_at().is_some()),
        "no timer for a dirty step"
    );
    while key.elapsed() < Duration::from_millis(850) {
        pass_time(cx, Duration::from_millis(20));
        frames(cx, &mut seen);
    }
    cx.simulate_event(ScrollEvent {
        position: at,
        delta: ScrollDelta::Pixels(point(px(0.), px(-4.))),
        ..Default::default()
    });
    let wheel = Instant::now();
    while wheel.elapsed() < Duration::from_millis(900) {
        pass_time(cx, Duration::from_millis(20));
        frames(cx, &mut seen);
        assert_eq!(published(cx, &nav, &root), order, "a step ran in the hold");
    }
    order = front(&order, "b");
    let end = Instant::now() + Duration::from_secs(5);
    while published(cx, &nav, &root) != order {
        assert!(Instant::now() < end, "no trailing step after the wheel");
        pass_time(cx, Duration::from_millis(20));
        frames(cx, &mut seen);
    }
    assert!(wheel.elapsed() >= Duration::from_millis(950));
}

/// Width of the details pane and of the centre pane now, from the last frame.
fn pane_widths(cx: &mut VisualTestContext) -> (f32, f32) {
    draw_twice(cx);
    let mut w = |id: &'static str| f32::from(cx.debug_bounds(id).expect(id).size.width);
    (w("details-pane"), w("centre-pane"))
}

fn near(got: f32, want: f32, what: &str) {
    assert!((got - want).abs() <= 1., "{what}: {got} px, want {want} px");
}

fn show_details(cx: &mut VisualTestContext, nav: &Entity<Navigator>, open: bool) {
    nav.update(cx, |v, cx| {
        v.details_open = open;
        cx.notify();
    });
    draw_twice(cx);
}

/// The widths of the details pane: default, expanded, dragged and saved. It needs no broker.
#[gpui_kit::test]
fn the_details_pane_keeps_its_default_expanded_dragged_and_saved_widths(cx: &mut TestAppContext) {
    {
        let (mut cx, nav) = open_empty(cx);
        let cx = &mut cx;
        default_width_check(cx, &nav);
        expanded_width_check(cx, &nav);
        show_details(cx, &nav, false);
        drag_saves_check(cx, &nav);
        run(cx, &nav, super::Cmd::ResetLayout);
        fits_after_drag_check(cx, &nav);
    }
    saved_width_check(cx);
}

/// With no saved widths, the details pane opens at its default width and the centre keeps the
/// rest. Hide and show keep the width. It needs no broker.
fn default_width_check(cx: &mut VisualTestContext, nav: &Entity<Navigator>) {
    // No resize: gpui-kit squeezed a panel that was hidden since the first frame.
    draw_twice(cx);
    let want = cx.update(|w, _| f32::from(super::ui(360.).to_pixels(w.rem_size())));
    insert_msg(cx, nav, "pw/a", "aa");
    let (right, centre) = pane_widths(cx);
    near(right, want, "right pane at first open");
    let left = cx.update(|w, _| f32::from(super::ui(260.).to_pixels(w.rem_size())));
    near(left + centre + right, 1400., "the centre keeps the rest");
    show_details(cx, nav, false);
    show_details(cx, nav, true);
    near(pane_widths(cx).0, want, "right pane after hide and show");
    assert!(nav.read_with(cx, |v, _| v.settings.ui.pane_widths.is_empty()));
}

/// A saved width is the width at the first open and after hide and show.
fn saved_width_check(cx: &mut TestAppContext) {
    let (mut cx, nav) = open_empty_with(cx, vec![260., 500.]);
    let cx = &mut cx;
    cx.simulate_resize(size(px(1600.), px(1000.)));
    draw_twice(cx);
    let want = cx.update(|w, _| f32::from(super::ui(500.).to_pixels(w.rem_size())));
    insert_msg(cx, &nav, "pw/b", "bb");
    near(pane_widths(cx).0, want, "saved width at first open");
    show_details(cx, &nav, false);
    show_details(cx, &nav, true);
    near(pane_widths(cx).0, want, "saved width after hide and show");
    assert_eq!(
        nav.read_with(cx, |v, _| v.settings.ui.pane_widths.clone()),
        vec![260., 500.]
    );
}

/// A pane that closes and opens again while expanded is expanded again, and Restore returns it
/// to the normal width. "Reset layout" ends Expand. It needs no broker.
fn expanded_width_check(cx: &mut VisualTestContext, nav: &Entity<Navigator>) {
    use super::Cmd;
    draw_twice(cx);
    let normal = cx.update(|w, _| f32::from(super::ui(360.).to_pixels(w.rem_size())));
    insert_msg(cx, nav, "pw/c", "cc");
    near(pane_widths(cx).0, normal, "normal width");
    run(cx, nav, Cmd::ToggleExpand);
    let wide = pane_widths(cx).0;
    assert!(wide > normal + 100., "expanded width {wide}");
    show_details(cx, nav, false);
    show_details(cx, nav, true);
    near(
        pane_widths(cx).0,
        wide,
        "expanded width after close and open",
    );
    assert!(nav.read_with(cx, |v, _| v.expanded));
    run(cx, nav, Cmd::ToggleExpand);
    near(pane_widths(cx).0, normal, "restored width");
    // Reset layout while closed: the next open is normal.
    run(cx, nav, Cmd::ToggleExpand);
    show_details(cx, nav, false);
    run(cx, nav, Cmd::ResetLayout);
    show_details(cx, nav, true);
    assert!(nav.read_with(cx, |v, _| !v.expanded));
    near(pane_widths(cx).0, normal, "width after reset layout");
}

/// A drag of the left handle with the details pane closed saves the widths and ends Expand,
/// also when no width was saved before.
fn drag_saves_check(cx: &mut VisualTestContext, nav: &Entity<Navigator>) {
    draw_twice(cx);
    assert!(nav.read_with(cx, |v, _| v.settings.ui.pane_widths.is_empty()));
    nav.update(cx, |v, _| v.expanded = true);
    let edge = cx.update(|w, _| f32::from(super::ui(260.).to_pixels(w.rem_size())));
    drag_handle(cx, edge, edge + 100.);
    nav.read_with(cx, |v, _| {
        assert!(!v.expanded, "the drag did not end Expand");
        let saved = &v.settings.ui.pane_widths;
        assert_eq!(saved.len(), 2, "widths not saved: {saved:?}");
        assert!(saved[0] > 300., "left width {}", saved[0]);
    });
}

/// The left pane at its widest while the details are closed, in a narrow window: the details
/// pane opens inside the window, and the centre keeps its least width.
fn fits_after_drag_check(cx: &mut VisualTestContext, nav: &Entity<Navigator>) {
    cx.simulate_resize(size(px(1100.), px(900.)));
    draw_twice(cx);
    let edge = cx.update(|w, _| f32::from(super::ui(260.).to_pixels(w.rem_size())));
    drag_handle(cx, edge, 1000.);
    show_details(cx, nav, true);
    draw_twice(cx);
    let (left, centre_min) = cx.update(|w, _| {
        let rem = w.rem_size();
        (
            f32::from(super::ui(420.).to_pixels(rem)),
            f32::from(super::ui(360.).to_pixels(rem)),
        )
    });
    let (right, centre) = pane_widths(cx);
    let pane = cx.debug_bounds("details-pane").expect("details pane");
    assert!(
        f32::from(pane.right()) <= 1100.5,
        "the pane ends at {} in a 1100 px window",
        f32::from(pane.right())
    );
    assert!(centre >= centre_min - 1., "centre {centre}");
    assert!(left + centre + right <= 1101., "{left} {centre} {right}");
}

fn run(cx: &mut VisualTestContext, nav: &Entity<Navigator>, cmd: super::Cmd) {
    cx.update(|w, cx| nav.update(cx, |v, cx| v.run_cmd(cmd, w, cx)));
    draw_twice(cx);
}

/// Drags the handle at `edge` (x) to `to` with the left mouse button.
fn drag_handle(cx: &mut VisualTestContext, edge: f32, to: f32) {
    use gpui_kit::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, point};
    let at = |x: f32| point(px(x), px(300.));
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: at(edge - 1.),
        modifiers: Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    });
    for x in [edge + 10., to] {
        cx.simulate_event(MouseMoveEvent {
            position: at(x),
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::none(),
        });
    }
    cx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: at(to),
        modifiers: Modifiers::none(),
        click_count: 1,
    });
    draw_twice(cx);
}

/// A saved profile for the test Mosquitto. Each spec becomes a valid log rule.
#[cfg(feature = "broker-tests")]
fn log_profile(
    name: &str,
    subscriptions: Vec<(String, navigator_core::model::Qos)>,
    logs: Vec<navigator_core::logrule::LogSpec>,
) -> Profile {
    Profile {
        name: name.into(),
        host: "localhost".into(),
        port: 18830,
        transport: Transport::Tcp,
        client_id: format!("nav-gui-{}", Uuid::new_v4()),
        subscriptions,
        logs: logs
            .into_iter()
            .map(navigator_core::logrule::LogRule::Valid)
            .collect(),
        ..Profile::default()
    }
}

/// Opens the window with this profile as the saved one. It does not connect.
#[cfg(feature = "broker-tests")]
fn open_profile(
    cx: &mut TestAppContext,
    profile: Profile,
) -> (VisualTestContext, Entity<Navigator>) {
    cx.executor().allow_parking();
    keyring_core::set_default_store(keyring_core::mock::Store::new().expect("mock keyring"));
    cx.update(|cx| {
        gpui_kit::init(cx);
        super::init(cx);
    });
    let mut settings = Settings {
        last_profile_id: Some(profile.id),
        profiles: vec![profile],
        ..Settings::default()
    };
    settings.ui.check_updates = false;
    open_load(
        cx,
        Load {
            settings,
            notice: None,
            read_only: false,
        },
    )
}

/// Opens the window with a saved profile that has one log rule (on) for `gl/<id>/#`, with a
/// file in `dir`. It does not connect.
#[cfg(feature = "broker-tests")]
fn open_logging(
    cx: &mut TestAppContext,
    id: &str,
    dir: &std::path::Path,
) -> (VisualTestContext, Entity<Navigator>, Uuid) {
    let rule = Uuid::new_v4();
    let spec = navigator_core::logrule::LogSpec {
        id: rule,
        filter: format!("gl/{id}/#"),
        path: dir.join("a.jsonl"),
        fields: Default::default(),
        on: true,
    };
    let (cx, nav) = open_profile(cx, log_profile("gui log", Vec::new(), vec![spec]));
    (cx, nav, rule)
}

#[cfg(feature = "broker-tests")]
fn received_count(v: &Navigator) -> usize {
    rows(v)
        .iter()
        .filter(|(d, _, _)| *d == Direction::Received)
        .count()
}

/// A log of the profile writes the messages of the connection to its file with the same time
/// text as the message list, and turning it off stops the file.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn a_log_of_the_profile_writes_the_messages_and_off_stops_the_file(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().expect("dir");
    let id = rid();
    let (mut cx, nav, rule) = open_logging(cx, &id, dir.path());
    let cx = &mut cx;
    click(cx, "connect");
    wait(cx, "connection", |cx| {
        nav.read_with(cx, |v, _| v.status.state == ConnState::Connected)
    });
    subscribe(cx, &nav, &format!("gl/{id}/#"));
    publish(cx, &format!("gl/{id}/a"), r#"{ "n": 1 }"#, true);
    wait(cx, "the record", |_| {
        records(&dir.path().join("a.jsonl")).len() == 1
    });
    let line = records(&dir.path().join("a.jsonl")).remove(0);
    assert_eq!(line["topic"], format!("gl/{id}/a"));
    assert_eq!(line["payload"], serde_json::json!({"n": 1}));
    let ts = line["ts"].as_str().expect("ts").to_string();
    assert_eq!(ts.len(), 29, "{ts}");
    // Off: the next message is not in the file.
    click_log_switch(cx, &format!("gl/{id}/#"));
    wait(cx, "the stop", |cx| {
        nav.read_with(cx, |v, _| {
            v.log_snapshot()
                .logs
                .get(&rule)
                .is_some_and(|s| s.state == crate::logwriter::LogState::Stopped)
        })
    });
    publish(cx, &format!("gl/{id}/a"), "two", false);
    wait(cx, "the second message", |cx| {
        nav.read_with(cx, |v, _| received_count(v) >= 2)
    });
    assert_eq!(records(&dir.path().join("a.jsonl")).len(), 1);
}

/// The palette Quit, the Quit shortcut (the action of the app) and the native close all seal the
/// writer: the records that the net thread accepted are in the file, and the log is closed.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn quit_and_the_native_close_seal_the_log(cx: &mut TestAppContext) {
    for mode in 0..3 {
        let dir = tempfile::tempdir().expect("dir");
        let id = rid();
        let (mut cx, nav, rule) = open_logging(cx, &id, dir.path());
        let cx = &mut cx;
        click(cx, "connect");
        wait(cx, "connection", |cx| {
            nav.read_with(cx, |v, _| v.status.state == ConnState::Connected)
        });
        subscribe(cx, &nav, &format!("gl/{id}/#"));
        for i in 0..3 {
            publish(cx, &format!("gl/{id}/q"), &format!("m{i}"), i == 0);
        }
        wait(cx, "3 messages", |cx| {
            nav.read_with(cx, |v, _| received_count(v) >= 3)
        });
        match mode {
            0 => cx.update(|w, cx| nav.update(cx, |v, cx| v.run_cmd(super::Cmd::Quit, w, cx))),
            // The same handler as `main`. The key reaches it through the `Root` of gpui-kit.
            1 => {
                cx.update(|_, cx| {
                    cx.on_action(|_: &crate::Quit, cx| super::quit_app(cx));
                });
                cx.simulate_keystrokes("secondary-q");
            }
            _ => assert!(!cx.simulate_close(), "the window stays until gpui quits"),
        }
        wait(cx, &format!("the seal (mode {mode})"), |cx| {
            nav.read_with(cx, |v, _| {
                v.log_snapshot()
                    .logs
                    .get(&rule)
                    .is_some_and(|s| s.state == crate::logwriter::LogState::Stopped)
            })
        });
        assert_eq!(records(&dir.path().join("a.jsonl")).len(), 3);
    }
}

/// A switch to another connection closes the logs of the old one first: five open logs do not
/// block the first retained message of the new connection.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn a_profile_switch_stops_the_old_logs_before_it_opens_the_new_ones(cx: &mut TestAppContext) {
    use navigator_core::logrule::LogSpec;
    let dir = tempfile::tempdir().expect("dir");
    let id = rid();
    let filters: Vec<String> = (0..5).map(|i| format!("gs/{id}/a{i}")).collect();
    let (mut cx, nav) = open_with_rules(cx, &filters, dir.path());
    let cx = &mut cx;
    click(cx, "connect");
    wait(cx, "connection", |cx| {
        nav.read_with(cx, |v, _| v.status.state == ConnState::Connected)
    });
    let ids: Vec<Uuid> = nav.read_with(cx, |v, _| {
        v.profile
            .iter()
            .flat_map(|p| p.logs.iter())
            .filter_map(|r| r.spec().map(|s| s.id))
            .collect()
    });
    cx.update(|_, cx| {
        nav.update(cx, |v, cx| {
            ids.iter().for_each(|i| v.set_log_on(*i, true, cx))
        });
    });
    wait(cx, "five open logs", |cx| {
        nav.read_with(cx, |v, _| {
            v.log_snapshot()
                .logs
                .values()
                .filter(|s| s.state == crate::logwriter::LogState::Writing)
                .count()
                == 5
        })
    });
    // A retained message for the second connection.
    let topic = format!("gs/{id}/b");
    cx.simulate_keystrokes("secondary-shift-n secondary-a");
    cx.simulate_input(&topic);
    cx.simulate_keystrokes("tab secondary-a");
    cx.simulate_input("kept");
    click(cx, "retain");
    click(cx, "send");
    pass_time(cx, Duration::from_millis(300));
    let file = dir.path().join("b.jsonl");
    let other = log_profile(
        "other",
        vec![(topic.clone(), navigator_core::model::Qos::AtMostOnce)],
        vec![LogSpec {
            id: Uuid::new_v4(),
            filter: topic,
            path: file.clone(),
            fields: Default::default(),
            on: true,
        }],
    );
    let other_id = other.id;
    nav.update(cx, |v, _| v.settings.profiles.push(other));
    cx.update(|w, cx| nav.update(cx, |v, cx| v.request_switch(other_id, true, w, cx)));
    cx.run_until_parked();
    draw_twice(cx);
    confirm_question(cx);
    settle_dialog(cx);
    wait(cx, "the new connection", |cx| {
        nav.read_with(cx, |v, _| {
            v.status.state == ConnState::Connected
                && v.profile.as_ref().is_some_and(|p| p.id == other_id)
        })
    });
    wait(
        cx,
        "the retained message of the new connection in its file",
        |_| records(&file).len() == 1,
    );
    assert_eq!(records(&file)[0]["payload"], "kept");
}

/// A log that cannot open turns the rule off and keeps its error on the row. Then the user
/// removes the cause and turns the log on in the popover. A manual disconnect closes the file,
/// and a moved file does not get the records of the next connection.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn a_failed_log_turns_off_and_a_disconnect_closes_the_log_file(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().expect("dir");
    // The file path is a folder: the writer cannot open it.
    std::fs::create_dir(dir.path().join("a.jsonl")).expect("folder");
    let id = rid();
    let (mut cx, nav, rule) = open_logging(cx, &id, dir.path());
    let cx = &mut cx;
    click(cx, "connect");
    wait(cx, "the failed open", |cx| {
        nav.read_with(cx, |v, _| !v.any_log_on())
    });
    nav.read_with(cx, |v, _| {
        let stat = v.log_snapshot().logs.get(&rule).expect("stat");
        assert!(
            matches!(&stat.state, crate::logwriter::LogState::Failed(t) if t.contains("folder")),
            "{stat:?}"
        );
    });

    std::fs::remove_dir(dir.path().join("a.jsonl")).expect("remove the folder");
    // The toast of the failure covers the Connect button until it ends.
    settle_dialog(cx);
    cx.executor().advance_clock(Duration::from_secs(10));
    settle_dialog(cx);
    click(cx, "connect");
    wait(cx, "the disconnect", |cx| {
        nav.read_with(cx, |v, _| v.status.state == ConnState::Disconnected)
    });
    click_log_switch(cx, &format!("gl/{id}/#"));
    assert!(nav.read_with(cx, |v, _| v.any_log_on()));
    let connect = |cx: &mut VisualTestContext| {
        click(cx, "connect");
        wait(cx, "connection", |cx| {
            nav.read_with(cx, |v, _| v.status.state == ConnState::Connected)
        });
        subscribe(cx, &nav, &format!("gl/{id}/#"));
    };
    connect(cx);
    publish(cx, &format!("gl/{id}/a"), "one", true);
    wait(cx, "the first record", |_| {
        records(&dir.path().join("a.jsonl")).len() == 1
    });
    click(cx, "connect");
    wait(cx, "the disconnect", |cx| {
        nav.read_with(cx, |v, _| v.status.state == ConnState::Disconnected)
    });
    let moved = dir.path().join("old.jsonl");
    std::fs::rename(dir.path().join("a.jsonl"), &moved).expect("rename");
    connect(cx);
    publish(cx, &format!("gl/{id}/a"), "two", false);
    wait(cx, "the record in the new file", |_| {
        records(&dir.path().join("a.jsonl")).len() == 1
    });
    let old = std::fs::read_to_string(&moved).expect("old file");
    assert_eq!(old.lines().count(), 1, "the moved file got a record");
}

/// Opens the Logs popover of the status bar, clicks the switch of the rule and closes it.
#[cfg(feature = "broker-tests")]
fn click_log_switch(cx: &mut VisualTestContext, filter: &str) {
    click(cx, "logs-button");
    draw_twice(cx);
    click(cx, format!("log-switch-{filter}").leak());
    cx.simulate_keystrokes("escape");
    draw_twice(cx);
}

/// The failure of an old attempt does not turn off a newer attempt of the rule. This is a
/// `Navigator` test, not a click test: the old failure has to be in the snapshot while the rule
/// is on again, and the GUI cannot set that up without a race with the writer.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn a_failure_of_an_old_attempt_does_not_turn_off_a_newer_attempt(cx: &mut TestAppContext) {
    use crate::logwriter::{LogStat, LogState};
    let dir = tempfile::tempdir().expect("dir");
    let (mut cx, nav, rule) = open_logging(cx, &rid(), dir.path());
    let cx = &mut cx;
    let failed = |ticket| LogStat {
        ticket,
        state: LogState::Failed("old".into()),
        records: 0,
        bytes: 0,
    };
    // Not connected: the user turns the rule off and on. The attempt is number 1 or more.
    nav.update(cx, |v, cx| {
        v.set_log_on(rule, false, cx);
        v.set_log_on(rule, true, cx);
        let current = v.log_attempt[&rule];
        v.log_snap.logs.insert(rule, failed(current - 1));
        v.log_reports(cx);
        assert!(v.any_log_on(), "an old failure turned the new attempt off");
        // The failure of this attempt turns the rule off.
        v.log_snap.logs.insert(rule, failed(current));
        v.log_reports(cx);
        assert!(!v.any_log_on());
    });
}

/// A rule that the user adds to a command line profile stays after a disconnect and a connect.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn a_command_line_profile_keeps_its_log_rule_across_a_reconnect(cx: &mut TestAppContext) {
    use navigator_core::logrule::LogSpec;
    cx.executor().allow_parking();
    keyring_core::set_default_store(keyring_core::mock::Store::new().expect("mock keyring"));
    cx.update(|cx| {
        gpui_kit::init(cx);
        super::init(cx);
    });
    let dir = tempfile::tempdir().expect("dir");
    let id = rid();
    let rule = Uuid::new_v4();
    let profile = log_profile(
        "cli",
        Vec::new(),
        vec![LogSpec {
            id: rule,
            filter: format!("gl/{id}/#"),
            path: dir.path().join("a.jsonl"),
            fields: Default::default(),
            on: false,
        }],
    );
    let mut settings = Settings::default();
    settings.ui.check_updates = false;
    let load = Load {
        settings,
        notice: None,
        read_only: false,
    };
    let (mut cx, nav) = open_cli(
        cx,
        load,
        Some(navigator_core::net::ConnectConfig::from(profile)),
    );
    let cx = &mut cx;
    let connected = |cx: &mut VisualTestContext| {
        wait(cx, "connection", |cx| {
            nav.read_with(cx, |v, _| v.status.state == ConnState::Connected)
        });
    };
    connected(cx);
    nav.update(cx, |v, cx| v.set_log_on(rule, true, cx));
    click(cx, "connect");
    wait(cx, "the disconnect", |cx| {
        nav.read_with(cx, |v, _| v.status.state == ConnState::Disconnected)
    });
    click(cx, "connect");
    connected(cx);
    subscribe(cx, &nav, &format!("gl/{id}/#"));
    publish(cx, &format!("gl/{id}/a"), "kept", true);
    wait(cx, "the record of the second connection", |_| {
        !records(&dir.path().join("a.jsonl")).is_empty()
    });
}

// -------------------------------------------------------------------------------------------
// Message logs: the dialog, the popover and the status bar button
// -------------------------------------------------------------------------------------------

/// The records of a log file as JSON values.
#[cfg(feature = "broker-tests")]
fn records(path: &std::path::Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// The path of the rule with this filter.
#[cfg(feature = "broker-tests")]
fn log_path(
    cx: &mut VisualTestContext,
    nav: &Entity<Navigator>,
    filter: &str,
) -> Option<std::path::PathBuf> {
    use navigator_core::logrule::LogRule;
    nav.read_with(cx, |v, _| {
        v.profile.as_ref()?.logs.iter().find_map(|r| match r {
            LogRule::Valid(s) if s.filter == filter => Some(s.path.clone()),
            _ => None,
        })
    })
}

#[cfg(feature = "broker-tests")]
fn log_count(cx: &mut VisualTestContext, nav: &Entity<Navigator>) -> usize {
    nav.read_with(cx, |v, _| v.profile.as_ref().map_or(0, |p| p.logs.len()))
}

/// Opens "Log to file…" in the `⋯` menu of the subscription row (Show only, Log to file…).
#[cfg(feature = "broker-tests")]
fn log_dialog_from_sub_menu(cx: &mut VisualTestContext, filter: &str) {
    draw_twice(cx);
    click(cx, sub_row_menu(filter));
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_keystrokes("home down enter");
    cx.run_until_parked();
    draw_twice(cx);
    assert!(
        cx.debug_bounds("log-start").is_some(),
        "the menu did not open the log dialog"
    );
}

/// Presses Enter in the filter field until the dialog starts the log (the prefilled folder and
/// file name come from a background task).
#[cfg(feature = "broker-tests")]
fn start_log_with_enter(cx: &mut VisualTestContext, nav: &Entity<Navigator>, n: usize) {
    wait(cx, "the started log", |cx| {
        cx.simulate_keystrokes("enter");
        log_count(cx, nav) >= n
    });
    settle_dialog(cx);
}

/// A log from the subscription menu: the folder and name are prefilled, Enter starts it, the
/// file has the record; the popover switch turns it off and on; Turn all off stops it.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn a_log_starts_from_the_subscription_menu_and_the_popover_switch_controls_it(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().expect("dir");
    super::logdialog::TEST_BASE.with(|b| *b.borrow_mut() = Some(dir.path().into()));
    let (mut cx, nav) = start(cx);
    let cx = &mut cx;
    let id = rid();
    let filter = format!("lg/{id}/#");
    assert!(
        cx.debug_bounds("logs-button").is_none(),
        "no log, no button"
    );
    subscribe(cx, &nav, &filter);
    log_dialog_from_sub_menu(cx, &filter);
    start_log_with_enter(cx, &nav, 1);
    let path = log_path(cx, &nav, &filter).expect("the rule");
    assert!(path.starts_with(dir.path()), "{path:?}");
    assert_eq!(
        path.file_name().and_then(|n| n.to_str()),
        Some(format!("lg-{id}-all.jsonl").as_str())
    );
    publish(cx, &format!("lg/{id}/a"), r#"{ "n": 1 }"#, true);
    wait(cx, "the record", |_| records(&path).len() == 1);
    assert_eq!(records(&path)[0]["payload"], serde_json::json!({"n": 1}));

    // The status bar button counts the log. The popover has the switch.
    draw_twice(cx);
    assert!(cx.debug_bounds("logs-button").is_some());
    click(cx, "logs-button");
    cx.run_until_parked();
    draw_twice(cx);
    let switch: &'static str = Box::leak(format!("log-switch-{filter}").into_boxed_str());
    click(cx, switch);
    wait(cx, "the stop", |cx| {
        nav.read_with(cx, |v, _| {
            v.profile
                .as_ref()
                .and_then(|p| p.logs.first())
                .and_then(|r| r.spec())
                .is_some_and(|s| !s.on)
        })
    });
    publish(cx, &format!("lg/{id}/a"), "two", false);
    wait(cx, "the second message", |cx| {
        nav.read_with(cx, |v, _| received_count(v) >= 2)
    });
    assert_eq!(records(&path).len(), 1, "an off log wrote");

    // On again, then "Turn all off".
    draw_twice(cx);
    // The click on Send in `publish` closed the popover.
    click(cx, "logs-button");
    cx.run_until_parked();
    draw_twice(cx);
    click(cx, switch);
    wait(cx, "the log on", |cx| {
        nav.read_with(cx, |v, _| v.any_log_on())
    });
    draw_twice(cx);
    click(cx, "logs-off-all");
    wait(cx, "all off", |cx| {
        nav.read_with(cx, |v, _| !v.any_log_on())
    });
}

/// Opens the `⋯` menu of a log row. The pointer goes away from the menu, so that no item is
/// selected by the pointer. The menu has no checked item: "down" then starts at the first item and
/// "up" at the last.
#[cfg(feature = "broker-tests")]
fn open_log_menu(cx: &mut VisualTestContext, filter: &str) {
    click(cx, Box::leak(format!("log-menu-{filter}").into_boxed_str()));
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_mouse_move(gpui_kit::point(px(2.), px(2.)), None, Modifiers::none());
    cx.run_until_parked();
    draw_twice(cx);
}

/// Clicks a field of the log dialog, replaces its text and waits for the draw.
#[cfg(feature = "broker-tests")]
fn type_into(cx: &mut VisualTestContext, selector: &'static str, text: &str) {
    click(cx, selector);
    cx.simulate_keystrokes("secondary-a");
    cx.simulate_input(text);
    cx.run_until_parked();
    draw_twice(cx);
}

/// `open_profile` with a log rule (off) for each filter, in `dir/r<i>.jsonl`.
#[cfg(feature = "broker-tests")]
fn open_with_rules(
    cx: &mut TestAppContext,
    filters: &[String],
    dir: &std::path::Path,
) -> (VisualTestContext, Entity<Navigator>) {
    let logs = filters
        .iter()
        .enumerate()
        .map(|(i, f)| navigator_core::logrule::LogSpec {
            id: Uuid::new_v4(),
            filter: f.clone(),
            path: dir.join(format!("r{i}.jsonl")),
            fields: Default::default(),
            on: false,
        })
        .collect();
    open_profile(cx, log_profile("gui log", Vec::new(), logs))
}

/// An existing file needs the "Add the records at the end of this file" box. The popover of five
/// logs has Add off, and Edit works only for a log that is off. Remove asks first. Escape closes
/// the popover and gives the focus back to the button; the last Remove gives it to the list.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn a_file_that_exists_needs_the_append_box_and_the_popover_limits_add_edit_and_remove(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().expect("dir");
    let id = rid();
    // One saved rule only: the dialog adds the second with an existing file.
    let filters: Vec<String> = (0..1).map(|i| format!("lg/{id}/{i}")).collect();
    let (mut cx, nav) = open_with_rules(cx, &filters, dir.path());
    let cx = &mut cx;
    click(cx, "connect");
    wait(cx, "connection", |cx| {
        nav.read_with(cx, |v, _| v.status.state == ConnState::Connected)
    });
    let old = dir.path().join("old.jsonl");
    std::fs::write(&old, "{\"old\":1}\n").expect("old file");

    // Palette: Log to file…, an empty filter. The new filter, the folder and an existing file.
    cx.simulate_keystrokes("secondary-k");
    cx.simulate_input("Log to file");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    draw_twice(cx);
    assert!(cx.debug_bounds("log-start").is_some(), "no dialog");
    let filter = format!("lg/{id}/new/#");
    cx.simulate_input(&filter);
    type_into(cx, "log-folder", dir.path().to_str().expect("utf8"));
    type_into(cx, "log-name", "old.jsonl");
    wait(cx, "the file check", |cx| {
        draw_twice(cx);
        cx.debug_bounds("log-append").is_some()
    });
    // Start is off until the box is checked: Enter changes nothing.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        log_count(cx, &nav),
        1,
        "Enter started with an existing file"
    );
    // The uncovered filter shows its note.
    assert!(cx.debug_bounds("log-coverage").is_some());
    click(cx, "log-append");
    draw_twice(cx);
    click(cx, "log-start");
    wait(cx, "the second log", |cx| log_count(cx, &nav) == 2);
    settle_dialog(cx);
    assert_eq!(log_path(cx, &nav, &filter), Some(old.clone()));
    subscribe(cx, &nav, &format!("lg/{id}/new/#"));
    publish(cx, &format!("lg/{id}/new/x"), "tail", true);
    wait(cx, "the appended record", |_| records(&old).len() == 2);
    assert_eq!(records(&old)[0]["old"], 1, "the old line changed");

    // Fill up to five logs by the rules (the popover Add is the entry point).
    nav.update(cx, |v, cx| {
        use navigator_core::logrule::{LogRule, LogSpec};
        for i in 0..3 {
            let spec = LogSpec {
                id: Uuid::new_v4(),
                filter: format!("lg/{id}/f{i}"),
                path: dir.path().join(format!("f{i}.jsonl")),
                fields: Default::default(),
                on: false,
            };
            v.profile
                .as_mut()
                .expect("profile")
                .logs
                .push(LogRule::Valid(spec));
        }
        cx.notify();
    });
    draw_twice(cx);
    click(cx, "logs-button");
    cx.run_until_parked();
    draw_twice(cx);
    click(cx, "logs-add");
    cx.run_until_parked();
    draw_twice(cx);
    assert!(
        cx.debug_bounds("log-start").is_none(),
        "Add opened a dialog at 5 logs"
    );

    // Escape closes the popover and gives the focus back to the button.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    draw_twice(cx);
    let button = nav.read_with(cx, |v, _| v.logs_focus.clone());
    assert!(
        cx.update(|w, _| button.is_focused(w)),
        "Escape did not return the focus to the Logs button"
    );

    // The log is on (the second one): its Edit… does not open. The first one is off: it does.
    let on_filter = filter.clone();
    let off_filter = format!("lg/{id}/0");
    click(cx, "logs-button");
    cx.run_until_parked();
    draw_twice(cx);
    let menu_of = |f: &str| -> &'static str { Box::leak(format!("log-menu-{f}").into_boxed_str()) };
    open_log_menu(cx, &on_filter);
    cx.simulate_keystrokes("down down down down down enter");
    cx.run_until_parked();
    draw_twice(cx);
    assert!(
        cx.debug_bounds("log-start").is_none(),
        "Edit opened for a log that is on"
    );
    // Whatever the key landed on (Remove asks), Escape cancels it.
    cx.simulate_keystrokes("escape");
    settle_dialog(cx);
    assert_eq!(log_count(cx, &nav), 5);
    click(cx, "logs-button");
    cx.run_until_parked();
    draw_twice(cx);
    if cx.debug_bounds(menu_of(&off_filter)).is_none() {
        click(cx, "logs-button");
        cx.run_until_parked();
        draw_twice(cx);
    }
    open_log_menu(cx, &off_filter);
    cx.simulate_keystrokes("down down down down down enter");
    cx.run_until_parked();
    draw_twice(cx);
    assert!(
        cx.debug_bounds("log-start").is_some(),
        "Edit did not open for a log that is off"
    );
    cx.simulate_keystrokes("escape");
    settle_dialog(cx);

    // Remove asks. Cancel keeps the rule. Remove removes it, and the file stays.
    for round in 0..2 {
        click(cx, "logs-button");
        cx.run_until_parked();
        draw_twice(cx);
        if cx.debug_bounds(menu_of(&off_filter)).is_none() {
            click(cx, "logs-button");
            cx.run_until_parked();
            draw_twice(cx);
        }
        open_log_menu(cx, &off_filter);
        cx.simulate_keystrokes("up enter");
        cx.run_until_parked();
        draw_twice(cx);
        assert!(
            cx.update(|w, cx| w.has_active_dialog(cx)),
            "Remove did not ask"
        );
        if round == 0 {
            cx.simulate_keystrokes("escape");
            settle_dialog(cx);
            assert_eq!(log_count(cx, &nav), 5, "Cancel removed the log");
        } else {
            cx.simulate_keystrokes("tab");
            press(cx, "enter");
            settle_dialog(cx);
            assert_eq!(log_count(cx, &nav), 4, "Remove did not remove the log");
        }
    }
    assert!(old.exists(), "Remove deleted the file");
}

/// "Also subscribe to this filter" adds the subscription after the log is on, so that the
/// retained message of the new subscription is in the file. A connection with no log has no
/// button. The last Remove sends the focus to the message list.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn also_subscribe_adds_the_subscription_and_the_retained_message_reaches_the_file(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().expect("dir");
    let (mut cx, nav) = start(cx);
    let cx = &mut cx;
    let id = rid();
    let topic = format!("lg/{id}/ret");
    // A retained message that the app does not subscribe to yet.
    cx.simulate_keystrokes("secondary-shift-n");
    click(cx, "retain");
    compose_in_open_composer(cx, &topic, "kept", true);
    click(cx, "send");
    wait(cx, "the sent row", |cx| {
        nav.read_with(cx, |v, _| {
            rows(v).contains(&(Direction::Sent, topic.clone(), "kept".into()))
        })
    });
    cx.simulate_keystrokes("secondary-k");
    cx.simulate_input("Log to file");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_input(&topic);
    type_into(cx, "log-folder", dir.path().to_str().expect("utf8"));
    type_into(cx, "log-name", "ret.jsonl");
    wait(cx, "the subscribe box", |cx| {
        draw_twice(cx);
        cx.debug_bounds("log-subscribe").is_some()
    });
    click(cx, "log-subscribe");
    draw_twice(cx);
    wait(cx, "the start", |cx| {
        click(cx, "log-start");
        log_count(cx, &nav) == 1
    });
    settle_dialog(cx);
    let path = dir.path().join("ret.jsonl");
    wait(cx, "the retained record", |_| records(&path).len() == 1);
    assert_eq!(records(&path)[0]["payload"], "kept");
    assert!(
        nav.read_with(cx, |v, _| v.subs.contains(&topic)),
        "no subscription"
    );

    // Clear the retained message again.
    publish(cx, &topic, "", false);

    // Remove the only log: the button goes away and the focus goes to the message list.
    draw_twice(cx);
    click(cx, "logs-button");
    cx.run_until_parked();
    draw_twice(cx);
    open_log_menu(cx, &topic);
    cx.simulate_keystrokes("end enter");
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_keystrokes("tab");
    press(cx, "enter");
    settle_dialog(cx);
    assert_eq!(log_count(cx, &nav), 0);
    assert!(
        cx.debug_bounds("logs-button").is_none(),
        "the button stays without a log"
    );
    let list = nav.read_with(cx, |v, _| v.list_focus.clone());
    assert!(
        cx.update(|w, _| list.is_focused(w)),
        "the focus is not on the message list"
    );
}

/// "Log to file…" in the Details `⋯` menu of a parent topic logs `topic/#`: the topic itself and
/// its subtopic reach the file. The palette "Logs: Turn all off" stops the log.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn log_to_file_from_the_details_menu_of_a_parent_topic_logs_the_topic_and_its_child(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().expect("dir");
    super::logdialog::TEST_BASE.with(|b| *b.borrow_mut() = Some(dir.path().into()));
    let (mut cx, nav) = start(cx);
    let cx = &mut cx;
    let root = format!("lgd{}", rid());
    subscribe(cx, &nav, &format!("{root}/#"));
    tree_view(cx, &nav);
    show_details(cx, &nav, true);
    publish(cx, &format!("{root}/a/b"), "child", true);
    wait(cx, "the child", |cx| {
        nav.read_with(cx, |v, _| v.store.find(&root).is_some())
    });
    draw_twice(cx);
    let at = row_center(cx, &nav, &root);
    cx.simulate_click(at, Modifiers::none());
    cx.run_until_parked();
    draw_twice(cx);
    click(cx, "details-more");
    cx.run_until_parked();
    draw_twice(cx);
    cx.simulate_mouse_move(gpui_kit::point(px(2.), px(2.)), None, Modifiers::none());
    cx.run_until_parked();
    draw_twice(cx);
    // Copy topic, (Copy payload: a parent has no payload), Publish to this topic, Log to file…
    cx.simulate_keystrokes("home down down enter");
    cx.run_until_parked();
    draw_twice(cx);
    assert!(cx.debug_bounds("log-start").is_some(), "no dialog");
    start_log_with_enter(cx, &nav, 1);
    let filter = format!("{root}/#");
    let path = log_path(cx, &nav, &filter).expect("the rule is for topic/#");
    publish(cx, &root, "parent", false);
    publish(cx, &format!("{root}/c"), "child2", false);
    wait(cx, "the two records", |_| records(&path).len() == 2);

    // The palette stops it.
    cx.simulate_keystrokes("secondary-k");
    cx.simulate_input("Logs: Turn all off");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    wait(cx, "all off", |cx| {
        nav.read_with(cx, |v, _| !v.any_log_on())
    });
}

/// Pause freezes the details pane and the tree counts. The broker sends more messages while the
/// view is paused: the Value, the History count and the counts of the tree stay as they were at
/// Pause, also after the user collapses and expands a parent. Resume shows the new values. The
/// same holds for a History of a message row that the user chose in the list.
#[cfg(feature = "broker-tests")]
#[gpui_kit::test]
fn pause_keeps_the_details_and_the_tree_counts_until_resume(cx: &mut TestAppContext) {
    let (mut cx, nav) = start(cx);
    let cx = &mut cx;
    let (u, b) = parent_tree(cx, &nav, "pf");
    let leaf = format!("{b}/c");
    publish(cx, &leaf, "two", false);
    let counts = |cx: &mut VisualTestContext| {
        nav.read_with(cx, |v, _| {
            let get = |t: &str| v.store.get(v.store.find(t).expect("topic")).expect("node");
            let (p, l) = (get(&u), get(&leaf));
            let hist = v.store.history(v.store.find(&leaf).expect("leaf")).count();
            (p.subtree_msgs, l.msg_count, hist)
        })
    };
    wait(cx, "two messages", |cx| counts(cx) == (2, 2, 2));
    let row = |cx: &mut VisualTestContext, t: &str| -> &'static str {
        let id = nav.read_with(cx, |v, _| v.store.find(t).expect("topic"));
        format!("tree-{}", super::node_key(id)).leak()
    };
    for t in [&u, &b] {
        let r = row(cx, t);
        double_click(cx, r);
        draw_twice(cx);
    }
    let r = row(cx, &leaf);
    click(cx, r);
    draw_twice(cx);
    wait(cx, "the value in the pane", |cx| {
        nav.read_with(cx, |v, cx| v.pane.read(cx).insp.full == "two")
    });
    let value =
        |cx: &mut VisualTestContext| nav.read_with(cx, |v, cx| v.pane.read(cx).insp.full.clone());
    // The History entries that the pane draws now. The test checks every message identity, not
    // only the entries that the store gives, so an extra entry also counts.
    let drawn = |cx: &mut VisualTestContext| {
        // A message identity comes from an insert or from an eviction of a latest value.
        let top = nav.read_with(cx, |v, _| 2 * v.store.stats().messages + 16);
        (1..=top)
            .filter(|q| cx.debug_bounds(format!("hist-{q}").leak()).is_some())
            .count()
    };

    click(cx, "pause");
    draw_twice(cx);
    assert!(nav.read_with(cx, |v, _| v.store.is_paused()));
    let seen = nav.read_with(cx, |v, _| v.store.stats().messages);
    publish(cx, &leaf, "three", false);
    publish(cx, &leaf, "four", false);
    wait(cx, "two messages while paused", |cx| {
        nav.read_with(cx, |v, _| v.store.stats().messages >= seen + 2)
    });
    draw_twice(cx);
    pass_time(cx, Duration::from_millis(300));
    draw_twice(cx);
    assert_eq!(value(cx), "two", "the Value stays");
    assert_eq!(counts(cx), (2, 2, 2), "the counts and the History stay");
    click(cx, "tab-history");
    draw_twice(cx);
    assert_eq!(
        drawn(cx),
        2,
        "the History tab draws the entries of the pause"
    );
    click(cx, "tab-message");
    draw_twice(cx);
    // A collapse and an expand take a new snapshot. It has the values of the pause.
    for _ in 0..2 {
        let r = row(cx, &u);
        double_click(cx, r);
        pass_time(cx, Duration::from_millis(200));
        draw_twice(cx);
    }
    assert_eq!(counts(cx), (2, 2, 2), "the counts stay after an expand");
    // A new click on the leaf shows the value of the pause, too.
    wait(cx, "the leaf row", |cx| {
        draw_twice(cx);
        let r = row(cx, &leaf);
        cx.debug_bounds(r).is_some()
    });
    let r = row(cx, &leaf);
    click(cx, r);
    draw_twice(cx);
    assert_eq!(value(cx), "two");

    click(cx, "pause");
    wait(cx, "the new value after Resume", |cx| {
        draw_twice(cx);
        value(cx) == "four"
    });
    assert_eq!(counts(cx), (4, 4, 4), "Resume shows the new values");

    // A row of the message list: its History does not grow while paused.
    click_at(cx, "view-switch", 0.25);
    draw_twice(cx);
    let row_id = nav.read_with(cx, |v, _| {
        (0..v.store.list_len())
            .find_map(|i| match v.store.list_row(i)? {
                RowView::Message {
                    id,
                    node: Some(_),
                    direction: Direction::Received,
                    ..
                } => Some(id),
                _ => None,
            })
            .expect("a received row")
    });
    click(cx, format!("msg-{}", row_id.0).leak());
    draw_twice(cx);
    click(cx, "tab-history");
    draw_twice(cx);
    assert_eq!(drawn(cx), 4);
    click(cx, "pause");
    draw_twice(cx);
    let seen = nav.read_with(cx, |v, _| v.store.stats().messages);
    publish(cx, &leaf, "five", false);
    wait(cx, "a message while paused", |cx| {
        nav.read_with(cx, |v, _| v.store.stats().messages > seen)
    });
    pass_time(cx, Duration::from_millis(300));
    draw_twice(cx);
    assert_eq!(counts(cx).2, 4, "the History of a row stays");
    assert_eq!(drawn(cx), 4, "the pane draws the same entries");
    click(cx, "pause");
    wait(cx, "the History after Resume", |cx| {
        draw_twice(cx);
        counts(cx).2 == 5 && drawn(cx) == 5
    });
}
