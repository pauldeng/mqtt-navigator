//! The broker summary: the label and value rows that the details pane shows from the `$SYS`
//! topics of Mosquitto. The code is free of gpui types and of the store, so tests can run it.

#![allow(dead_code)] // used in the next commit

use std::time::SystemTime;

use crate::messages::group_digits;

/// The filter of the subscription that the summary needs.
pub const SYS_FILTER: &str = "$SYS/#";

/// How a value shows.
#[derive(Clone, Copy)]
enum Fmt {
    Text,
    Uptime,
    Count,
    /// A rate in messages for each minute.
    PerMin,
    /// A rate in bytes for each minute.
    BytesPerMin,
    Bytes,
}

/// Label, topic and format of each row, in the order of the summary.
const ROWS: [(&str, &str, Fmt); 11] = [
    ("Version", "$SYS/broker/version", Fmt::Text),
    ("Uptime", "$SYS/broker/uptime", Fmt::Uptime),
    (
        "Clients connected",
        "$SYS/broker/clients/connected",
        Fmt::Count,
    ),
    (
        "Subscriptions",
        "$SYS/broker/subscriptions/count",
        Fmt::Count,
    ),
    (
        "Retained messages",
        "$SYS/broker/retained messages/count",
        Fmt::Count,
    ),
    (
        "MQTT packets in",
        "$SYS/broker/load/messages/received/1min",
        Fmt::PerMin,
    ),
    (
        "MQTT packets out",
        "$SYS/broker/load/messages/sent/1min",
        Fmt::PerMin,
    ),
    (
        "Data in",
        "$SYS/broker/load/bytes/received/1min",
        Fmt::BytesPerMin,
    ),
    (
        "Data out",
        "$SYS/broker/load/bytes/sent/1min",
        Fmt::BytesPerMin,
    ),
    (
        "Dropped publishes since start",
        "$SYS/broker/publish/messages/dropped",
        Fmt::Count,
    ),
    ("Heap in use", "$SYS/broker/heap/current", Fmt::Bytes),
];

/// The topics that the summary reads.
pub fn topics() -> impl Iterator<Item = &'static str> {
    ROWS.iter().map(|r| r.1)
}

/// A stored value, as far as the summary needs it.
pub struct Value<'a> {
    pub payload: &'a [u8],
    pub truncated: bool,
    pub at: SystemTime,
}

/// What the pane shows.
#[derive(Debug, PartialEq)]
pub enum Body {
    /// No value to show yet (also a broker that sends no known value).
    Empty,
    /// The `$SYS/#` row failed. The text is its reason.
    Failed(String),
    /// The view is paused.
    Paused,
    Rows {
        rows: Vec<(&'static str, String)>,
        /// The arrival time of the newest value that shows.
        last: SystemTime,
        /// The connection is down: the rows stay and carry the tag "Disconnected".
        disconnected: bool,
    },
}

/// The body of the summary. `failed`: the reason of the failed `$SYS/#` row. `value` reads the
/// latest value of a topic. It is not called while paused.
pub fn body<'a>(
    failed: Option<&str>,
    paused: bool,
    disconnected: bool,
    value: impl Fn(&str) -> Option<Value<'a>>,
) -> Body {
    if let Some(reason) = failed {
        return Body::Failed(reason.to_owned());
    }
    if paused {
        return Body::Paused;
    }
    let mut rows = Vec::new();
    let mut last: Option<SystemTime> = None;
    for (label, topic, fmt) in ROWS {
        let Some(v) = value(topic) else { continue };
        if v.truncated {
            continue;
        }
        let Some(text) = format_value(fmt, v.payload) else {
            continue;
        };
        last = Some(last.map_or(v.at, |l| l.max(v.at)));
        rows.push((label, text));
    }
    match last {
        Some(last) => Body::Rows {
            rows,
            last,
            disconnected,
        },
        None => Body::Empty,
    }
}

fn format_value(fmt: Fmt, payload: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(payload).ok()?.trim();
    if text.is_empty() {
        return None;
    }
    match fmt {
        Fmt::Text => Some(text.to_owned()),
        Fmt::Uptime => {
            let n = text.strip_suffix(" seconds").unwrap_or(text);
            Some(uptime(n.parse().ok()?))
        }
        Fmt::Count => Some(group_digits(text.parse().ok()?)),
        Fmt::PerMin => Some(format!(
            "{} /min",
            group_digits(number(text)?.round() as u64)
        )),
        Fmt::BytesPerMin => Some(format!("{}/min", bytes(number(text)?))),
        Fmt::Bytes => Some(bytes(number(text)?)),
    }
}

/// A finite number that is not negative. Mosquitto sends rates as decimals.
fn number(text: &str) -> Option<f64> {
    text.parse::<f64>()
        .ok()
        .filter(|n| n.is_finite() && *n >= 0.)
}

/// `2 d 3 h 4 min`. Below one minute: `45 s`. The seconds of a longer time are cut.
fn uptime(secs: u64) -> String {
    let (d, h, m) = (secs / 86_400, secs % 86_400 / 3_600, secs % 3_600 / 60);
    match (d, h, m) {
        (0, 0, 0) => format!("{secs} s"),
        (0, 0, m) => format!("{m} min"),
        (0, h, m) => format!("{h} h {m} min"),
        (d, h, m) => format!("{d} d {h} h {m} min"),
    }
}

/// A size with a binary unit: `836 KiB`, `1.5 MiB`. One decimal below 10 units.
fn bytes(n: f64) -> String {
    let mut v = n;
    let mut unit = "B";
    for u in ["KiB", "MiB", "GiB"] {
        if v < 1024. {
            break;
        }
        v /= 1024.;
        unit = u;
    }
    if unit == "B" || v >= 10. {
        format!("{} {unit}", group_digits(v.round() as u64))
    } else {
        format!("{v:.1} {unit}")
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::{Duration, UNIX_EPOCH};

    use super::{Body, Value, body, uptime};

    fn at(s: u64) -> std::time::SystemTime {
        UNIX_EPOCH + Duration::from_secs(s)
    }

    /// Topic, payload and arrival second.
    fn run(vals: &[(&str, &str, u64)], failed: Option<&str>, paused: bool) -> Body {
        run_with(vals, failed, paused, false)
    }

    fn run_with(
        vals: &[(&str, &str, u64)],
        failed: Option<&str>,
        paused: bool,
        disconnected: bool,
    ) -> Body {
        let map: HashMap<_, _> = vals.iter().map(|(t, p, s)| (*t, (*p, *s))).collect();
        body(failed, paused, disconnected, |t| {
            map.get(t).map(|(p, s)| Value {
                payload: p.as_bytes(),
                truncated: false,
                at: at(*s),
            })
        })
    }

    fn rows(b: Body) -> Vec<(&'static str, String)> {
        match b {
            Body::Rows { rows, .. } => rows,
            other => panic!("not rows: {other:?}"),
        }
    }

    #[test]
    fn rows_from_the_mosquitto_values() {
        let b = run(
            &[
                ("$SYS/broker/version", "mosquitto version 2.1.2", 5),
                ("$SYS/broker/uptime", "183840 seconds", 9),
                ("$SYS/broker/clients/connected", "1240", 7),
                ("$SYS/broker/load/messages/received/1min", "114.6", 8),
                ("$SYS/broker/load/bytes/sent/1min", "506000.00", 6),
                ("$SYS/broker/heap/current", "855000", 2),
                ("$SYS/broker/load/bytes/received/1min", "569446.41", 3),
                ("$SYS/broker/publish/messages/dropped", "0", 1),
            ],
            None,
            false,
        );
        let Body::Rows { rows, last, .. } = b else {
            panic!("rows")
        };
        assert_eq!(last, at(9));
        let got: Vec<_> = rows.iter().map(|(l, v)| format!("{l}={v}")).collect();
        assert_eq!(
            got,
            [
                "Version=mosquitto version 2.1.2",
                "Uptime=2 d 3 h 4 min",
                "Clients connected=1 240",
                "MQTT packets in=115 /min",
                "Data in=556 KiB/min",
                "Data out=494 KiB/min",
                "Dropped publishes since start=0",
                "Heap in use=835 KiB",
            ]
        );
    }

    #[test]
    fn uptime_units() {
        assert_eq!(uptime(45), "45 s");
        assert_eq!(uptime(60), "1 min");
        assert_eq!(uptime(3_725), "1 h 2 min");
        assert_eq!(uptime(93_840), "1 d 2 h 4 min");
    }

    #[test]
    fn a_value_that_does_not_parse_or_is_empty_does_not_show() {
        let b = run(
            &[
                ("$SYS/broker/uptime", "soon", 1),
                ("$SYS/broker/clients/connected", "", 1),
                ("$SYS/broker/subscriptions/count", "-3", 1),
                ("$SYS/broker/load/messages/sent/1min", "NaN", 1),
                ("$SYS/broker/retained messages/count", "12", 4),
            ],
            None,
            false,
        );
        assert_eq!(rows(b), [("Retained messages", "12".to_owned())]);
    }

    #[test]
    fn a_truncated_value_does_not_show() {
        let b = body(None, false, false, |_| {
            Some(Value {
                payload: b"mosquitto",
                truncated: true,
                at: at(1),
            })
        });
        assert_eq!(b, Body::Empty);
    }

    #[test]
    fn the_states() {
        // No value at all: a broker that sends no known value.
        assert_eq!(run(&[], None, false), Body::Empty);
        assert_eq!(
            run(&[("$SYS/broker/other", "1", 1)], None, false),
            Body::Empty
        );
        // The row failed: the reason, also when paused.
        let f = Some("Not authorized.");
        assert_eq!(run(&[], f, false), Body::Failed("Not authorized.".into()));
        assert_eq!(run(&[], f, true), Body::Failed("Not authorized.".into()));
        // Disconnected: the rows stay, with the tag.
        let b = run_with(
            &[("$SYS/broker/uptime", "70 seconds", 3)],
            None,
            false,
            true,
        );
        assert!(matches!(
            b,
            Body::Rows {
                disconnected: true,
                ..
            }
        ));
        // Paused: no lookup at all.
        let b = body(None, true, false, |_| panic!("no lookup while paused"));
        assert_eq!(b, Body::Paused);
    }
}
