//! The log rules of a profile (message logging to files). A rule is a topic filter, a file path,
//! a field set and an on/off state. The settings file keeps the rules of each profile in a
//! `logs` list. A rule that is not valid stays in the list as raw JSON with its error, so the
//! settings file never fails because of one bad rule and no data is lost on save.

use std::path::PathBuf;

use serde::{Deserialize, Serialize, Serializer};
use serde_json::value::RawValue;
use uuid::Uuid;

use crate::logfmt::LogFields;
use crate::topic;

/// A profile has at most this many log rules.
pub const MAX_LOGS: usize = 5;

/// A valid log rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogSpec {
    pub id: Uuid,
    /// A topic filter without `$share/`.
    pub filter: String,
    /// The absolute path of the log file.
    pub path: PathBuf,
    #[serde(default)]
    pub fields: LogFields,
    /// The user wants this log to write while the connection is up.
    #[serde(default)]
    pub on: bool,
}

impl LogSpec {
    /// The checks of Load, Add and Edit. `Err` is the text for the user.
    pub fn check(&self) -> Result<(), String> {
        if topic::is_shared(&self.filter) {
            return Err("Enter the topic filter without $share.".into());
        }
        if let Some(why) = topic::filter_error(&self.filter) {
            return Err(format!("The topic filter is not valid ({why})."));
        }
        if !self.fields.any() {
            return Err("Turn on at least one field.".into());
        }
        if !self.path.is_absolute() {
            return Err("The file path must be absolute.".into());
        }
        if self.path.to_str().is_none() {
            return Err("The file path is not valid text.".into());
        }
        Ok(())
    }
}

/// One entry of the `logs` list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogRule {
    Valid(LogSpec),
    /// The JSON text of the entry as it was in the file, and the reason. It stays off.
    Invalid {
        raw: String,
        error: String,
    },
}

impl LogRule {
    pub fn spec(&self) -> Option<&LogSpec> {
        match self {
            Self::Valid(s) => Some(s),
            Self::Invalid { .. } => None,
        }
    }
}

impl Serialize for LogRule {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Valid(spec) => spec.serialize(s),
            Self::Invalid { raw, .. } => match RawValue::from_string(raw.clone()) {
                Ok(v) => v.serialize(s),
                Err(_) => s.serialize_none(),
            },
        }
    }
}

/// The `filter` text of the raw JSON of an invalid rule, if it has one (the Edit dialog starts
/// with it).
pub fn raw_filter(raw: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(raw)
        .ok()?
        .get("filter")?
        .as_str()
        .map(str::to_string)
}

/// Decodes the raw JSON text of a `logs` value. Each entry is decoded alone. The second value
/// is the number of entries beyond [`MAX_LOGS`] that were ignored.
pub fn decode_logs(raw: &str) -> (Vec<LogRule>, usize) {
    let Ok(items) = serde_json::from_str::<Vec<&RawValue>>(raw) else {
        let error = "The log rules are not a list.".to_string();
        return (
            vec![LogRule::Invalid {
                raw: raw.to_string(),
                error,
            }],
            0,
        );
    };
    let ignored = items.len().saturating_sub(MAX_LOGS);
    let mut out: Vec<LogRule> = Vec::new();
    for item in items.into_iter().take(MAX_LOGS) {
        let rule = match serde_json::from_str::<LogSpec>(item.get()) {
            Err(e) => Err(format!("The log rule is not valid ({e}).")),
            Ok(spec) => spec.check().and_then(|()| {
                let clash = out.iter().filter_map(LogRule::spec).any(|o| {
                    o.id == spec.id
                        || topic::Filter::new(&o.filter) == topic::Filter::new(&spec.filter)
                });
                if clash {
                    Err("Another log has this filter.".to_string())
                } else {
                    Ok(spec)
                }
            }),
        };
        out.push(match rule {
            Ok(spec) => LogRule::Valid(spec),
            Err(error) => LogRule::Invalid {
                raw: item.get().to_string(),
                error,
            },
        });
    }
    (out, ignored)
}

/// Where the `logs` values of the profiles are in `text`, as `(start, end, profile index)`.
/// `None`: the text has no such list (the normal parse will report the error).
fn log_spans(text: &str) -> Vec<(usize, usize, usize)> {
    #[derive(Deserialize)]
    struct Top<'a> {
        #[serde(borrow, default)]
        profiles: Vec<P<'a>>,
    }
    #[derive(Deserialize)]
    struct P<'a> {
        #[serde(borrow, default)]
        logs: Option<&'a RawValue>,
    }
    let Ok(top) = serde_json::from_str::<Top<'_>>(text) else {
        return Vec::new();
    };
    let base = text.as_ptr() as usize;
    top.profiles
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let raw = p.logs?.get();
            let start = (raw.as_ptr() as usize).checked_sub(base)?;
            Some((start, start + raw.len(), i))
        })
        .collect()
}

/// Cuts the `logs` values out of the settings text (each becomes `[]`), so a value such as
/// `1e400` cannot fail the whole file. Returns the new text and the raw values by profile index.
pub fn split_logs(text: &str) -> (String, Vec<(usize, String)>) {
    let spans = log_spans(text);
    let mut out = String::with_capacity(text.len());
    let mut taken = Vec::new();
    let mut at = 0;
    for (start, end, index) in spans {
        out.push_str(&text[at..start]);
        out.push_str("[]");
        taken.push((index, text[start..end].to_string()));
        at = end;
    }
    out.push_str(&text[at..]);
    (out, taken)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An absolute path on every system, as JSON text.
    fn abs(name: &str) -> PathBuf {
        std::env::temp_dir().join(name)
    }

    fn rule(n: u128, filter: &str) -> String {
        format!(
            r#"{{"id":"{}","filter":"{filter}","path":{},"on":true}}"#,
            Uuid::from_u128(n),
            serde_json::to_string(&abs(&format!("{n}.jsonl"))).expect("json")
        )
    }

    #[test]
    fn a_bad_rule_stays_invalid_beside_good_rules() {
        let raw = format!(
            "[{}, {{\"id\":1e400}}, {}, {}, {}]",
            rule(1, "a/#"),
            rule(2, "b/+"),
            rule(3, "$share/g/c"),
            rule(4, "a/#"),
        );
        let (rules, ignored) = decode_logs(&raw);
        assert_eq!(ignored, 0);
        let kinds: Vec<bool> = rules.iter().map(|r| r.spec().is_some()).collect();
        assert_eq!(kinds, [true, false, true, false, false]);
        // A save writes the bad entries back as they were.
        let json = serde_json::to_string(&rules).expect("json");
        let (again, _) = decode_logs(&json);
        assert_eq!(again, rules);
        assert!(json.contains("1e400"));
    }

    #[test]
    fn rules_beyond_five_are_ignored_and_a_non_list_is_one_invalid_entry() {
        let many = (1..=7)
            .map(|n| rule(n, &format!("t{n}")))
            .collect::<Vec<_>>();
        let (rules, ignored) = decode_logs(&format!("[{}]", many.join(",")));
        assert_eq!((rules.len(), ignored), (5, 2));
        let (rules, _) = decode_logs("7");
        assert!(matches!(rules.as_slice(), [LogRule::Invalid { .. }]));
    }

    #[test]
    fn checks_name_the_problem() {
        let mut s = LogSpec {
            id: Uuid::nil(),
            filter: "a/#".into(),
            path: abs("x.jsonl"),
            fields: LogFields::default(),
            on: false,
        };
        assert_eq!(s.check(), Ok(()));
        s.path = "x.jsonl".into();
        assert!(s.check().is_err());
        s.path = abs("x");
        s.fields = LogFields {
            ts: false,
            topic: false,
            payload: false,
            ..LogFields::default()
        };
        assert!(s.check().is_err());
        s.fields = LogFields::default();
        s.filter = "a/#/b".into();
        assert!(s.check().is_err());
    }

    #[test]
    fn split_cuts_only_the_logs_values() {
        let text = r#"{"profiles":[{"name":"a","logs":[{"x":1e400}]},{"name":"b"},{"logs":[]}]}"#;
        let (cut, taken) = split_logs(text);
        assert_eq!(
            cut,
            r#"{"profiles":[{"name":"a","logs":[]},{"name":"b"},{"logs":[]}]}"#
        );
        assert_eq!(taken[0], (0, r#"[{"x":1e400}]"#.to_string()));
        assert_eq!(taken.len(), 2);
    }
}
