//! The record format of a message log (JSON Lines). Pure functions, no I/O.
//!
//! One record is one line: a JSON object with the keys `ts`, `topic`, `payload`,
//! `payload_encoding`, `qos`, `retain`, `size` and `props`, in this order.

use serde::{Deserialize, Serialize};

use crate::decode::{json_valid, to_base64};
use crate::model::Incoming;
use crate::net::Protocol;

/// A copy of `src` without the four JSON white-space bytes (space, tab, CR, LF) outside strings.
/// The bytes inside strings, the key order and the number text do not change.
///
/// The input must be valid JSON (see [`json_valid`]). For other input the result is not defined,
/// but the function does not fail.
pub fn minify_json(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    let (mut in_string, mut escaped) = (false, false);
    for &b in src {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            continue;
        } else if b == b'"' {
            in_string = true;
        }
        out.push(b);
    }
    out
}

/// True if a `\uXXXX` escape in `json` is a surrogate that is not part of a valid high + low pair.
/// The input must be valid JSON, where a backslash occurs only inside a string.
fn has_lone_surrogate(json: &[u8]) -> bool {
    let code = |at: usize| -> Option<u32> {
        let hex = json.get(at..at + 4)?;
        u32::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()
    };
    let mut i = 0;
    while i < json.len() {
        if json[i] != b'\\' {
            i += 1;
        } else if json.get(i + 1) != Some(&b'u') {
            i += 2;
        } else {
            match code(i + 2) {
                Some(0xD800..=0xDBFF) => {
                    let low = json.get(i + 6..i + 8) == Some(b"\\u")
                        && matches!(code(i + 8), Some(0xDC00..=0xDFFF));
                    if !low {
                        return true;
                    }
                    i += 12;
                }
                Some(0xDC00..=0xDFFF) => return true,
                _ => i += 6,
            }
        }
    }
    false
}

/// How the payload goes into a record (design 3.1).
enum PayloadKind<'a> {
    /// Not valid UTF-8: Base64 text.
    Base64,
    /// Valid JSON: the minified JSON value.
    Json(Vec<u8>),
    /// Any other text: a JSON string.
    Text(&'a str),
}

fn classify(payload: &[u8]) -> PayloadKind<'_> {
    let Ok(text) = std::str::from_utf8(payload) else {
        return PayloadKind::Base64;
    };
    if !text.starts_with('\u{FEFF}') && json_valid(payload).is_ok() && !has_lone_surrogate(payload)
    {
        PayloadKind::Json(minify_json(payload))
    } else {
        PayloadKind::Text(text)
    }
}

/// The fields of a record. `ts`, `topic` and `payload` are on by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogFields {
    pub ts: bool,
    pub topic: bool,
    pub payload: bool,
    pub qos: bool,
    pub retain: bool,
    pub size: bool,
    pub props: bool,
}

impl Default for LogFields {
    fn default() -> Self {
        Self {
            ts: true,
            topic: true,
            payload: true,
            qos: false,
            retain: false,
            size: false,
            props: false,
        }
    }
}

/// A field set that no record can use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LogFieldsError {
    #[error("Turn on at least one field.")]
    NoField,
}

impl LogFields {
    /// At least one field must be on.
    pub fn validate(&self) -> Result<(), LogFieldsError> {
        let any = self.ts
            || self.topic
            || self.payload
            || self.qos
            || self.retain
            || self.size
            || self.props;
        any.then_some(()).ok_or(LogFieldsError::NoField)
    }
}

/// Appends `s` as a JSON string.
fn push_str(out: &mut Vec<u8>, s: &str) {
    // A `String` always serializes, and a `Vec` write cannot fail.
    if serde_json::to_writer(&mut *out, s).is_err() {
        out.extend_from_slice(b"\"\"");
    }
}

fn push_opt(out: &mut Vec<u8>, s: Option<&str>) {
    match s {
        Some(s) => push_str(out, s),
        None => out.extend_from_slice(b"null"),
    }
}

/// Appends one record line (ended by `\n`) for `msg` to `out`. `ts` is the receive time, already
/// formatted by the caller. The record has only the fields that are on in `fields`.
///
/// `props` is `null` for MQTT 3.1.1. Otherwise it is
/// `{"content_type":…,"response_topic":…,"user":[["name","value"],…]}` with `null` for an absent
/// value. A caller that wants an error for an empty field set uses [`LogFields::validate`].
pub fn encode_record(out: &mut Vec<u8>, fields: &LogFields, ts: &str, msg: &Incoming) {
    let mut first = true;
    let mut key = |out: &mut Vec<u8>, k: &str| {
        out.push(if first { b'{' } else { b',' });
        first = false;
        out.push(b'"');
        out.extend_from_slice(k.as_bytes());
        out.extend_from_slice(b"\":");
    };
    if fields.ts {
        key(out, "ts");
        push_str(out, ts);
    }
    if fields.topic {
        key(out, "topic");
        push_str(out, &msg.topic);
    }
    if fields.payload {
        key(out, "payload");
        match classify(&msg.payload) {
            PayloadKind::Json(v) => out.extend_from_slice(&v),
            PayloadKind::Text(t) => push_str(out, t),
            PayloadKind::Base64 => {
                push_str(out, &to_base64(&msg.payload, false));
                key(out, "payload_encoding");
                out.extend_from_slice(b"\"base64\"");
            }
        }
    }
    if fields.qos {
        key(out, "qos");
        out.extend_from_slice(msg.qos.as_u8().to_string().as_bytes());
    }
    if fields.retain {
        key(out, "retain");
        out.extend_from_slice(if msg.retain { b"true" } else { b"false" });
    }
    if fields.size {
        key(out, "size");
        out.extend_from_slice(msg.payload.len().to_string().as_bytes());
    }
    if fields.props {
        key(out, "props");
        if msg.protocol == Protocol::V311 {
            out.extend_from_slice(b"null");
        } else {
            out.extend_from_slice(b"{\"content_type\":");
            push_opt(out, msg.props.content_type.as_deref());
            out.extend_from_slice(b",\"response_topic\":");
            push_opt(out, msg.props.response_topic.as_deref());
            out.extend_from_slice(b",\"user\":");
            if msg.props.user.is_empty() {
                out.extend_from_slice(b"null");
            }
            for (i, (k, v)) in msg.props.user.iter().enumerate() {
                out.push(if i == 0 { b'[' } else { b',' });
                out.push(b'[');
                push_str(out, k);
                out.push(b',');
                push_str(out, v);
                out.push(b']');
            }
            if !msg.props.user.is_empty() {
                out.push(b']');
            }
            out.push(b'}');
        }
    }
    if first {
        out.push(b'{');
    }
    out.extend_from_slice(b"}\n");
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::SystemTime;

    use bytes::Bytes;
    use serde_json::{Value, json};

    use super::*;
    use crate::model::{MsgProps, Qos};

    fn min(s: &str) -> String {
        String::from_utf8(minify_json(s.as_bytes())).expect("utf-8")
    }

    #[test]
    fn minify_table() {
        let cases = [
            (" \t\r\n{ \"a\" : [ 1 , 2 ] }\n\r\t ", r#"{"a":[1,2]}"#),
            ("1", "1"),
            (r#"{"a b":" x\ty\n "}"#, r#"{"a b":" x\ty\n "}"#),
            (r#"["a\"  b","c"  ]"#, r#"["a\"  b","c"]"#),
            (r#"[ "\\" , "x y" ]"#, r#"["\\","x y"]"#),
            (r#"[ "\\\\" , "x y" ]"#, r#"["\\\\","x y"]"#),
            (r#"[ "\\\"" , "x y" ]"#, r#"["\\\"","x y"]"#),
            (r#"[ "\\\\\"  " , 1 ]"#, r#"["\\\\\"  ",1]"#),
            (
                "[1e400, 123456789012345678901234567890, 1.50, -0.0E+10]",
                "[1e400,123456789012345678901234567890,1.50,-0.0E+10]",
            ),
            (
                "{\"b\" : 1, \"a\" : 2, \"b\" : 3}",
                r#"{"b":1,"a":2,"b":3}"#,
            ),
            ("\"  \"", "\"  \""),
            ("\"\u{e9} \u{1F600}\" ", "\"\u{e9} \u{1F600}\""),
        ];
        for (src, want) in cases {
            assert_eq!(min(src), want, "{src}");
        }
    }

    #[test]
    fn minify_deep_nesting() {
        let src = format!("{} 1 {}", "[ ".repeat(200), " ]".repeat(200));
        assert_eq!(
            min(&src),
            format!("{}1{}", "[".repeat(200), "]".repeat(200))
        );
    }

    fn msg(payload: &[u8]) -> Incoming {
        Incoming {
            generation: 1,
            topic: Arc::from("a/b"),
            payload: Bytes::copy_from_slice(payload),
            qos: Qos::AtLeastOnce,
            retain: true,
            props: MsgProps::default(),
            received_at: SystemTime::UNIX_EPOCH,
            protocol: Protocol::V5,
            seq: 0,
            fresh_tick: 0,
        }
    }

    const TS: &str = "2026-12-14T21:47:38.123+12:00";

    /// The one record line for `m`. It ends with one newline and has no other raw newline.
    fn line(fields: &LogFields, m: &Incoming) -> Vec<u8> {
        let mut out = b"prefix\n".to_vec();
        encode_record(&mut out, fields, TS, m);
        let out = out.split_off(7);
        assert_eq!(out.last(), Some(&b'\n'));
        assert!(!out[..out.len() - 1].contains(&b'\n'));
        assert!(!out[..out.len() - 1].contains(&b'\r'));
        out
    }

    fn record(fields: &LogFields, m: &Incoming) -> Value {
        serde_json::from_slice(&line(fields, m)).expect("record is JSON")
    }

    fn payload_of(p: &[u8]) -> Value {
        record(&LogFields::default(), &msg(p))["payload"].clone()
    }

    #[test]
    fn classification() {
        // Base64 comes first: invalid UTF-8 inside a JSON string, and binary.
        let bad_in_json = b"{\"a\":\"\xff\"}";
        assert_eq!(payload_of(bad_in_json), json!("eyJhIjoi/yJ9"));
        assert_eq!(payload_of(&[0, 159, 146, 150]), json!("AJ+Slg=="));
        let r = record(&LogFields::default(), &msg(&[0xff]));
        assert_eq!(r["payload_encoding"], json!("base64"));
        // A JSON value is not a string.
        assert_eq!(payload_of(b" { \"t\" : 21.5 } "), json!({"t": 21.5}));
        assert_eq!(payload_of(b"42"), json!(42));
        assert_eq!(payload_of(b"null"), Value::Null);
        assert_eq!(payload_of(b"\"abc\""), json!("abc"));
        assert_eq!(payload_of("\"\u{1F600}\"".as_bytes()), json!("\u{1F600}"));
        assert_eq!(payload_of(br#""\ud83d\ude00""#), json!("\u{1F600}"));
        // Text: a JSON string of the text. No payload_encoding key.
        let r = record(&LogFields::default(), &msg(b"hello world"));
        assert_eq!(r["payload"], json!("hello world"));
        assert!(r.get("payload_encoding").is_none());
        assert_eq!(payload_of(b""), json!(""));
        assert_eq!(payload_of(b"{\"a\":"), json!("{\"a\":"));
        let text = "line1\nline2\r\n\t\"q\" \\";
        assert_eq!(payload_of(text.as_bytes()), json!(text));
        // A BOM makes the text a string.
        assert_eq!(
            payload_of(b"\xef\xbb\xbf{\"a\":1}"),
            json!("\u{feff}{\"a\":1}")
        );
        // A lone surrogate escape makes the text a string.
        for lone in [
            r#""\ud800""#,
            r#""\uDBFF""#,
            r#""\udc00""#,
            r#""\ud800\u0041""#,
            r#""\ud800x""#,
            r#""\ude00\ud83d""#,
            r#"["\ud83d\ude00","\ud800"]"#,
        ] {
            assert_eq!(payload_of(lone.as_bytes()), json!(lone), "{lone}");
        }
        // An escaped backslash before `u` is not an escape.
        assert_eq!(payload_of(br#""\\ud800""#), json!("\\ud800"));
        // Big numbers keep their text.
        let l = line(
            &LogFields::default(),
            &msg(b"[1e400, 123456789012345678901234567890]"),
        );
        let l = String::from_utf8(l).expect("utf-8");
        assert!(l.contains("[1e400,123456789012345678901234567890]"), "{l}");
        // Deep JSON is a value. serde_json cannot parse it back (depth limit), so check the text.
        let deep = format!("{}1{}", "[".repeat(200), "]".repeat(200));
        let mut l = line(&LogFields::default(), &msg(deep.as_bytes()));
        assert!(String::from_utf8_lossy(&l).ends_with(&format!(":{deep}}}\n")));
        l.pop();
        assert!(json_valid(&l).is_ok());
    }

    #[test]
    fn fields_default_and_validate() {
        let d = LogFields::default();
        assert!(d.ts && d.topic && d.payload && !d.qos && !d.retain && !d.size && !d.props);
        assert_eq!(d.validate(), Ok(()));
        let none = LogFields {
            ts: false,
            topic: false,
            payload: false,
            ..d
        };
        assert_eq!(none.validate(), Err(LogFieldsError::NoField));
        assert_eq!(LogFields { qos: true, ..none }.validate(), Ok(()));
        // The saved form: a missing key takes the default.
        let f: LogFields = serde_json::from_str(r#"{"size":true}"#).expect("parse");
        assert_eq!(f, LogFields { size: true, ..d });
        let v = serde_json::to_value(f).expect("to");
        assert_eq!(serde_json::from_value::<LogFields>(v).expect("from"), f);
    }

    #[test]
    fn record_default_fields() {
        let m = msg(br#"{ "t": 21.5, "unit": "C" }"#);
        let want = format!(
            "{{\"ts\":\"{TS}\",\"topic\":\"a/b\",\"payload\":{{\"t\":21.5,\"unit\":\"C\"}}}}\n"
        );
        assert_eq!(
            String::from_utf8(line(&LogFields::default(), &m)).expect("utf-8"),
            want
        );
    }

    #[test]
    fn record_all_fields_and_order() {
        let all = LogFields {
            ts: true,
            topic: true,
            payload: true,
            qos: true,
            retain: true,
            size: true,
            props: true,
        };
        let mut m = msg(&[0xff, 0x00]);
        m.props = MsgProps {
            content_type: Some("text/\"x\"".into()),
            response_topic: None,
            user: vec![
                ("k".into(), "v1".into()),
                ("k".into(), "v\n2".into()),
                ("a".into(), String::new()),
            ],
            ..MsgProps::default()
        };
        let l = String::from_utf8(line(&all, &m)).expect("utf-8");
        let keys = [
            "ts",
            "topic",
            "payload",
            "payload_encoding",
            "qos",
            "retain",
            "size",
            "props",
        ];
        let pos: Vec<usize> = keys
            .iter()
            .map(|k| l.find(&format!("\"{k}\":")).expect(k))
            .collect();
        assert!(pos.windows(2).all(|w| w[0] < w[1]), "{l}");
        let v: Value = serde_json::from_str(&l).expect("json");
        assert_eq!(v["payload"], json!("/wA="));
        assert_eq!(v["qos"], json!(1));
        assert_eq!(v["retain"], json!(true));
        assert_eq!(v["size"], json!(2));
        assert_eq!(
            v["props"],
            json!({"content_type": "text/\"x\"", "response_topic": null,
                   "user": [["k", "v1"], ["k", "v\n2"], ["a", ""]]})
        );
        // The key order inside props.
        assert!(l.contains(
            r#""props":{"content_type":"text/\"x\"","response_topic":null,"user":[["k","v1"]"#
        ));
    }

    #[test]
    fn record_props_variants() {
        let only = LogFields {
            ts: false,
            topic: false,
            payload: false,
            props: true,
            ..LogFields::default()
        };
        let m = msg(b"x");
        assert_eq!(
            line(&only, &m),
            b"{\"props\":{\"content_type\":null,\"response_topic\":null,\"user\":null}}\n"
        );
        let mut v311 = msg(b"x");
        v311.protocol = Protocol::V311;
        v311.props.content_type = Some("ignored".into());
        assert_eq!(line(&only, &v311), b"{\"props\":null}\n");
        let mut r = msg(b"x");
        r.retain = false;
        r.qos = Qos::AtMostOnce;
        let f = LogFields {
            ts: false,
            topic: false,
            payload: false,
            qos: true,
            retain: true,
            size: true,
            props: false,
        };
        assert_eq!(line(&f, &r), b"{\"qos\":0,\"retain\":false,\"size\":1}\n");
    }

    #[test]
    fn record_without_payload_has_no_encoding_key() {
        let f = LogFields {
            payload: false,
            ..LogFields::default()
        };
        let r = record(&f, &msg(&[0xff]));
        assert!(r.get("payload").is_none() && r.get("payload_encoding").is_none());
        assert_eq!(r["topic"], json!("a/b"));
    }

    #[test]
    fn record_escapes_hostile_text() {
        let text = "a\nb\u{2028}\"\\\u{1}";
        let mut m = msg(text.as_bytes());
        m.topic = Arc::from("t\n\"\\\u{7f}/\u{e9}");
        let r = record(&LogFields::default(), &m);
        assert_eq!(r["topic"], json!("t\n\"\\\u{7f}/\u{e9}"));
        assert_eq!(r["payload"], json!(text));
        // The caller formats ts, but a bad one still cannot break the line.
        let mut out = Vec::new();
        encode_record(&mut out, &LogFields::default(), "x\ny\"", &m);
        assert_eq!(out.iter().filter(|&&b| b == b'\n').count(), 1);
        assert!(serde_json::from_slice::<Value>(&out).is_ok());
    }

    #[test]
    fn records_append_one_line_each() {
        let mut out = Vec::new();
        let f = LogFields::default();
        encode_record(&mut out, &f, TS, &msg(b"1"));
        encode_record(&mut out, &f, TS, &msg(b"two"));
        let lines: Vec<&[u8]> = out.split(|&b| b == b'\n').collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[2].is_empty());
        assert!(
            lines[..2]
                .iter()
                .all(|l| serde_json::from_slice::<Value>(l).is_ok())
        );
    }
}
