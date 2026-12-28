//! Reads the connections of the `settings.json` file of MQTT Explorer. The file holds passwords
//! in clear text. No password goes into the result, and no error has text from the file.
//! The key `ConnectionManager_connections` holds an object: one connection for each ID.

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;
use uuid::Uuid;

use crate::model::Qos;
use crate::net::Protocol;
use crate::profile::{Profile, Transport, dedupe_names};

/// The most connections that one file can have.
const MAX_CONNECTIONS: usize = 1000;
const KEY: &str = "ConnectionManager_connections";

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ImportError {
    #[error("This is not an MQTT Explorer settings file.")]
    NotExplorer,
    #[error("The file has no valid connection.")]
    NoneValid,
    #[error("The file has more than {MAX_CONNECTIONS} connections.")]
    TooMany,
}

/// The result of [`import`].
#[derive(Debug)]
pub struct Imported {
    /// New profiles with fresh IDs, in the order of their names.
    pub profiles: Vec<Profile>,
    /// The profiles that had certificate files in MQTT Explorer. The files are not imported.
    /// IDs, not names: the caller can still rename a profile.
    pub without_certificates: Vec<Uuid>,
    /// Connections that are not valid.
    pub skipped: usize,
    /// A QoS 2 subscription is now QoS 1.
    pub qos_lowered: bool,
}

/// The fields that the app reads. It has no password field.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Connection {
    #[serde(rename = "type")]
    kind: String,
    protocol: String,
    #[serde(default)]
    name: String,
    host: String,
    port: u16,
    base_path: Option<String>,
    #[serde(default)]
    encryption: bool,
    cert_validation: Option<bool>,
    username: Option<String>,
    client_id: Option<String>,
    #[serde(default)]
    subscriptions: Vec<Subscription>,
    self_signed_certificate: Option<IgnoredAny>,
    client_certificate: Option<IgnoredAny>,
    client_key: Option<IgnoredAny>,
}

/// Old files have a list of filters.
#[derive(Deserialize)]
#[serde(untagged)]
enum Subscription {
    Filter(String),
    WithQos { topic: String, qos: u8 },
}

/// True for the client ID that MQTT Explorer makes by itself. Both apps with one ID would
/// disconnect each other.
fn is_generated_id(id: &str) -> bool {
    id.strip_prefix("mqtt-explorer-")
        .is_some_and(|hex| hex.len() == 8 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// `None`: the connection is not valid. The second value is true for a lowered QoS.
fn profile_of(c: Connection) -> Option<(Profile, bool)> {
    if c.kind != "mqtt" {
        return None;
    }
    let mut p = Profile::new();
    p.transport = match (c.protocol.as_str(), c.encryption) {
        ("mqtt", false) => Transport::Tcp,
        ("mqtt", true) => Transport::Tls,
        ("ws", false) => Transport::Ws,
        ("ws", true) => Transport::Wss,
        _ => return None,
    };
    if p.transport.is_websocket() {
        // MQTT Explorer puts one "/" before the base path, whatever it starts with.
        p.ws_path = format!("/{}", c.base_path.unwrap_or_default());
    }
    c.host.trim().clone_into(&mut p.host);
    p.port = c.port;
    p.name = match c.name.trim() {
        "" => p.host.clone(),
        name => name.to_owned(),
    };
    p.verify_tls = c.cert_validation.unwrap_or(true);
    p.username = c.username.filter(|u| !u.is_empty());
    if let Some(id) = c
        .client_id
        .filter(|id| !id.is_empty() && !is_generated_id(id))
    {
        p.client_id = id;
    }
    // The file has no version, and the library of MQTT Explorer then uses 3.1.1.
    p.protocol = Protocol::V311;
    let mut lowered = false;
    let mut seen = std::collections::HashSet::new();
    p.subscriptions = Vec::new();
    for s in c.subscriptions {
        let (filter, qos) = match s {
            Subscription::Filter(f) => (f, 0),
            Subscription::WithQos { topic, qos } => (topic, qos),
        };
        let (qos, is_lowered) = match qos {
            0 => (Qos::AtMostOnce, false),
            1 => (Qos::AtLeastOnce, false),
            2 => (Qos::AtLeastOnce, true),
            _ => return None,
        };
        // A repeated filter is dropped, so its QoS is not reported.
        if seen.insert(filter.clone()) {
            lowered |= is_lowered;
            p.subscriptions.push((filter, qos));
        }
    }
    p.validate(&[]).ok()?;
    Some((p, lowered))
}

/// Reads the connections of `json`. A name that clashes with `existing` (or with an earlier
/// imported profile) gets the suffix " (2)", " (3)" and so on. One bad connection does not fail
/// the others. Nothing is changed on failure.
pub fn import(json: &str, existing: &[Profile]) -> Result<Imported, ImportError> {
    let root: Value = serde_json::from_str(json).map_err(|_| ImportError::NotExplorer)?;
    let Value::Object(mut root) = root else {
        return Err(ImportError::NotExplorer);
    };
    let Some(Value::Object(list)) = root.remove(KEY) else {
        return Err(ImportError::NotExplorer);
    };
    // `dedupe_names` is quadratic for equal names.
    if list.len() > MAX_CONNECTIONS {
        return Err(ImportError::TooMany);
    }
    let mut out = Imported {
        profiles: Vec::new(),
        without_certificates: Vec::new(),
        skipped: 0,
        qos_lowered: false,
    };
    for (_, value) in list {
        let connection = Connection::deserialize(value).ok();
        let certificates = connection.as_ref().is_some_and(|c| {
            c.self_signed_certificate.is_some()
                || c.client_certificate.is_some()
                || c.client_key.is_some()
        });
        match connection.and_then(profile_of) {
            Some((p, lowered)) => {
                out.qos_lowered |= lowered;
                if certificates {
                    out.without_certificates.push(p.id);
                }
                out.profiles.push(p);
            }
            None => out.skipped += 1,
        }
    }
    if out.profiles.is_empty() {
        return Err(ImportError::NoneValid);
    }
    out.profiles.sort_by_cached_key(|p| p.name.to_lowercase());
    dedupe_names(&mut out.profiles, existing);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file with these connections (written by hand).
    fn file(connections: &[&str]) -> String {
        let list: Vec<String> = connections
            .iter()
            .enumerate()
            .map(|(i, c)| format!("\"id{i}\": {c}"))
            .collect();
        format!(
            "{{\"ConnectionManager_connections\": {{{}}}, \"Settings\": {{}}}}",
            list.join(",")
        )
    }

    fn connection(extra: &str) -> String {
        format!(r#"{{"type":"mqtt","protocol":"mqtt","name":"lab","host":"h","port":1883{extra}}}"#)
    }

    fn one(c: &str) -> Profile {
        let mut all = import(&file(&[c]), &[]).expect("import").profiles;
        assert_eq!(all.len(), 1);
        all.remove(0)
    }

    #[test]
    fn a_full_connection_is_mapped() {
        let c = r#"{"configVersion":1,"type":"mqtt","id":"x","name":"Plant","host":" broker.test ",
            "port":8883,"protocol":"mqtt","encryption":true,"certValidation":false,
            "username":"u","password":"pw-secret","clientId":"my-client",
            "changeSet":{"password":"pw-secret"},
            "subscriptions":[{"topic":"a/#","qos":1},{"topic":"b","qos":0},{"topic":"a/#","qos":0}]}"#;
        let imported = import(&file(&[c]), &[]).expect("import");
        let p = &imported.profiles[0];
        assert_eq!(
            (p.name.as_str(), p.host.as_str(), p.port, p.transport),
            ("Plant", "broker.test", 8883, Transport::Tls)
        );
        assert_eq!(p.username.as_deref(), Some("u"));
        assert_eq!(p.client_id, "my-client");
        assert_eq!(p.protocol, Protocol::V311);
        assert!(!p.verify_tls);
        assert_eq!(
            p.subscriptions,
            [
                ("a/#".into(), Qos::AtLeastOnce),
                ("b".into(), Qos::AtMostOnce)
            ]
        );
        assert!(!imported.qos_lowered && imported.without_certificates.is_empty());
        assert!(!format!("{imported:?}").contains("pw-secret"));
        // Every other field is the default of a new profile.
        assert_eq!(
            (p.keepalive_secs, p.clean_start, &p.will),
            (60, true, &None)
        );
    }

    #[test]
    fn transports_paths_and_defaults() {
        let base = |protocol: &str, encryption: bool, path: &str| {
            one(&format!(
                r#"{{"type":"mqtt","protocol":"{protocol}","host":"h","port":1,"encryption":{encryption}{path}}}"#
            ))
        };
        assert_eq!(base("mqtt", false, "").transport, Transport::Tcp);
        // The base path is for WebSocket only.
        assert_eq!(base("mqtt", false, r#","basePath":"x""#).ws_path, "/mqtt");
        assert_eq!(base("ws", false, "").transport, Transport::Ws);
        assert_eq!(base("ws", true, "").transport, Transport::Wss);
        assert_eq!(base("ws", false, "").ws_path, "/");
        assert_eq!(base("ws", false, r#","basePath":"mqtt""#).ws_path, "/mqtt");
        assert_eq!(
            base("ws", false, r#","basePath":"/mqtt""#).ws_path,
            "//mqtt"
        );
        // An empty name is the host. No certValidation means: verify.
        let p = base("mqtt", true, "");
        assert_eq!((p.name.as_str(), p.verify_tls), ("h", true));
        // No subscriptions: the default `#` of a new profile goes away.
        assert!(p.subscriptions.is_empty());
        assert_eq!(p.username, None);
        assert_eq!(one(&connection(r#","username":"""#)).username, None);
    }

    #[test]
    fn a_generated_client_id_gets_a_new_one() {
        for extra in [
            "",
            r#","clientId":"""#,
            r#","clientId":"mqtt-explorer-0a1b2c3d""#,
        ] {
            let p = one(&connection(extra));
            assert!(
                p.client_id.starts_with("mqtt-navigator-"),
                "{}",
                p.client_id
            );
        }
        for kept in ["mqtt-explorer-0a1b2c3", "mqtt-explorer-0a1b2c3g", "mine"] {
            let p = one(&connection(&format!(r#","clientId":"{kept}""#)));
            assert_eq!(p.client_id, kept);
        }
    }

    #[test]
    fn old_subscription_form_qos_2_and_certificates() {
        let old = connection(r##","subscriptions":["#","a/b"]"##);
        assert_eq!(
            one(&old).subscriptions,
            [
                ("#".into(), Qos::AtMostOnce),
                ("a/b".into(), Qos::AtMostOnce)
            ]
        );
        let new = connection(
            r#","subscriptions":[{"topic":"a","qos":2}],"clientKey":{"name":"k","data":"AA=="}"#,
        );
        let imported = import(&file(&[&new]), &[]).expect("import");
        assert!(imported.qos_lowered);
        assert_eq!(imported.profiles[0].subscriptions[0].1, Qos::AtLeastOnce);
        assert_eq!(imported.without_certificates, [imported.profiles[0].id]);
        assert_eq!(imported.profiles[0].client_key, None);
    }

    #[test]
    fn a_dropped_duplicate_does_not_report_a_lowered_qos() {
        for (first, second, qos, lowered) in [
            (0, 2, Qos::AtMostOnce, false),
            (2, 0, Qos::AtLeastOnce, true),
        ] {
            let c = connection(&format!(
                r#","subscriptions":[{{"topic":"a","qos":{first}}},{{"topic":"a","qos":{second}}}]"#
            ));
            let imported = import(&file(&[&c]), &[]).expect("import");
            assert_eq!(imported.profiles[0].subscriptions, [("a".into(), qos)]);
            assert_eq!(imported.qos_lowered, lowered);
        }
    }

    #[test]
    fn a_bad_connection_is_skipped_and_the_others_stay() {
        let good = connection("");
        let bad = [
            connection(r#","subscriptions":[{"topic":"a/#/b","qos":0}]"#),
            connection(r#","subscriptions":[{"topic":"a","qos":3}]"#),
            r#"{"type":"mqtt","protocol":"mqtt","host":" ","port":1}"#.into(),
            r#"{"type":"mqtt","protocol":"mqtts","host":"h","port":1}"#.into(),
            r#"{"type":"other","protocol":"mqtt","host":"h","port":1}"#.into(),
            r#"{"type":"mqtt","protocol":"mqtt","host":"h","port":"1883"}"#.into(),
            r#"{"type":"mqtt","protocol":"mqtt","host":"h","port":70000}"#.into(),
            "7".into(),
        ];
        let mut all: Vec<&str> = bad.iter().map(String::as_str).collect();
        all.push(&good);
        let imported = import(&file(&all), &[]).expect("import");
        assert_eq!((imported.profiles.len(), imported.skipped), (1, bad.len()));
        assert!(!imported.qos_lowered);
    }

    #[test]
    fn names_are_ordered_and_unique() {
        let named = |n: &str| {
            format!(r#"{{"type":"mqtt","protocol":"mqtt","name":"{n}","host":"h","port":1}}"#)
        };
        let existing = [Profile {
            name: "Beta".into(),
            ..Profile::new()
        }];
        let (b, a, a2) = (named("beta"), named("alpha"), named("alpha"));
        let got = import(&file(&[&b, &a, &a2]), &existing).expect("import");
        let names: Vec<&str> = got.profiles.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["alpha", "alpha (2)", "beta (2)"]);
        assert_ne!(got.profiles[0].id, got.profiles[1].id);
    }

    #[test]
    fn errors_have_no_text_of_the_file() {
        for text in [
            "",
            "pw-secret",
            "[1]",
            "{}",
            r#"{"ConnectionManager_connections": "pw-secret"}"#,
        ] {
            let why = import(text, &[]).expect_err(text);
            assert_eq!(why, ImportError::NotExplorer);
            assert!(!why.to_string().contains("pw-secret"));
        }
        assert_eq!(
            import(&file(&[]), &[]).expect_err("empty"),
            ImportError::NoneValid
        );
        let invalid = r#"{"type":"mqtt","password":"pw-secret"}"#;
        assert_eq!(
            import(&file(&[invalid]), &[]).expect_err("invalid"),
            ImportError::NoneValid
        );
        let c = connection("");
        let most = vec![c.as_str(); MAX_CONNECTIONS];
        assert_eq!(
            import(&file(&most), &[])
                .expect("at the limit")
                .profiles
                .len(),
            MAX_CONNECTIONS
        );
        let more = vec![c.as_str(); MAX_CONNECTIONS + 1];
        assert_eq!(
            import(&file(&more), &[]).expect_err("too many"),
            ImportError::TooMany
        );
    }
}
